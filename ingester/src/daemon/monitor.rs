//! Passive HTTP readers of the daemon's atomic status file and best-effort JSON logs.
mod requests;
use crate::layout::Root;
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
        mpsc::{sync_channel, SyncSender},
        Arc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const QUEUE: usize = 256;
const DEADLINE: Duration = Duration::from_secs(1);
const TICK: Duration = Duration::from_millis(50);

pub(super) struct Monitor {
    server: Option<StatusServer>,
    logs: Logger,
    pub(super) telemetry: super::telemetry::Telemetry,
}

pub struct StatusServer {
    address: SocketAddr,
    stop: Arc<AtomicBool>,
    readers: Vec<JoinHandle<()>>,
}

impl StatusServer {
    /// Serve only published snapshots, even while the ingester owns the root.
    pub fn start(root: &Path, bind: SocketAddr) -> io::Result<Self> {
        if !bind.ip().is_loopback() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "status requires loopback",
            ));
        }
        let listener = Arc::new(TcpListener::bind(bind)?);
        listener.set_nonblocking(true)?;
        let mut monitor = Self {
            address: listener.local_addr()?,
            stop: Arc::new(AtomicBool::new(false)),
            readers: Vec::new(),
        };
        // One stalled client must not hold up the next probe.
        let scrape = Arc::new(AtomicBool::new(false));
        let requests = Arc::new(requests::Requests::new());
        for _ in 0..2 {
            let requests = requests.clone();
            let scrape = scrape.clone();
            let stop = monitor.stop.clone();
            let socket = listener.clone();
            let path = root.join("run/status.json");
            monitor
                .readers
                .push(
                    thread::Builder::new()
                        .name("status".into())
                        .spawn(move || {
                            while !stop.load(Relaxed) {
                                match socket.accept() {
                                    Ok((client, _)) => {
                                        let _ = serve(client, &path, &stop, &scrape, &requests);
                                    }
                                    Err(_) => thread::park_timeout(TICK),
                                }
                            }
                        })?,
                );
        }
        Ok(monitor)
    }

    pub fn address(&self) -> SocketAddr {
        self.address
    }
}

impl Monitor {
    pub(super) fn start(root: &Root, bind: Option<SocketAddr>) -> io::Result<Self> {
        Ok(Self {
            server: bind
                .map(|addr| StatusServer::start(root.path(), addr))
                .transpose()?,
            logs: Logger::start(log_sink())?,
            telemetry: super::telemetry::Telemetry::start(root.path()),
        })
    }

    pub(super) fn address(&self) -> Option<SocketAddr> {
        self.server.as_ref().map(StatusServer::address)
    }

    /// Pass only fixed event labels and catalog identities, never diagnostics.
    pub(super) fn event(&self, event: &str, feed: Option<&str>, time: u64) {
        self.telemetry.event(event, feed);
        self.logs.event(event, feed, time);
    }
    pub(super) fn settled(
        &self,
        name: &str,
        kind: super::schedule::ResultKind,
        row: &super::Row,
        shared: bool,
        time: u64,
    ) {
        self.telemetry
            .settled(name, kind, row.timings.as_ref(), row.error, shared);
        self.logs.event(kind.label(), Some(name), time);
    }

    pub(super) fn dropped(&self) -> u64 {
        self.logs.dropped.load(Relaxed)
    }
}

impl Drop for StatusServer {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        for reader in self.readers.drain(..) {
            reader.thread().unpark();
            let _ = reader.join();
        }
    }
}

fn serve(
    mut client: TcpStream,
    path: &Path,
    stop: &AtomicBool,
    scrape: &AtomicBool,
    requests: &requests::Requests,
) -> io::Result<()> {
    let mut observation = requests.begin();
    client.set_nonblocking(false)?;
    client.set_read_timeout(Some(TICK))?;
    client.set_write_timeout(Some(TICK))?;
    let until = Instant::now() + DEADLINE;
    let active = || !stop.load(Relaxed) && Instant::now() < until;
    let mut buffer = [0; 8192];
    let mut used = 0usize;
    while active() {
        let scan = used.saturating_sub(3);
        match client.read(&mut buffer[used..]) {
            Ok(0) => return Ok(()),
            Ok(n) => used += n,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                ) =>
            {
                continue
            }
            Err(e) => return Err(e),
        }
        if buffer[scan..used].windows(4).any(|s| s == b"\r\n\r\n") {
            break;
        }
        if used == buffer.len() {
            return error(
                client,
                &mut observation,
                431,
                "Request Header Fields Too Large",
            );
        }
    }
    if !active() {
        return Ok(());
    }
    let Some(end) = buffer[..used].windows(2).position(|w| w == b"\r\n") else {
        return Ok(());
    };
    let Ok(line) = std::str::from_utf8(&buffer[..end]) else {
        return error(client, &mut observation, 400, "Bad Request");
    };
    let Some(request) = line.strip_prefix("GET ") else {
        return error(client, &mut observation, 405, "Method Not Allowed");
    };
    let Some(route) = request
        .strip_suffix(" HTTP/1.1")
        .or_else(|| request.strip_suffix(" HTTP/1.0"))
    else {
        return error(client, &mut observation, 400, "Bad Request");
    };
    observation.route(route);
    let selection = match route {
        "/metrics" | "/status" | "/api/v1/status" => None,
        "/api/v1/feeds" => Some(None),
        _ => match route
            .strip_prefix("/api/v1/feeds/")
            .and_then(|n| iprange_livedb::FeedName::new(n).ok())
        {
            Some(name) => Some(Some(name)),
            None => return error(client, &mut observation, 404, "Not Found"),
        },
    };
    // Length and bytes must come from the same inode across atomic replacement.
    if !fs::symlink_metadata(path).is_ok_and(|m| m.is_file()) {
        return error(client, &mut observation, 503, "Service Unavailable");
    }
    let Ok(status) = File::open(path) else {
        return error(client, &mut observation, 503, "Service Unavailable");
    };
    struct Scrape<'a>(&'a AtomicBool);
    impl Drop for Scrape<'_> {
        fn drop(&mut self) {
            self.0.store(false, Relaxed);
        }
    }
    let mut content_type = "application/json";
    let _guard;
    let (length, mut body): (u64, Box<dyn Read>) = if route == "/metrics" {
        if scrape.swap(true, Relaxed) {
            return error(client, &mut observation, 503, "Service Unavailable");
        }
        _guard = Scrape(scrape);
        let Some(mut bytes) = super::telemetry::render(status) else {
            return error(client, &mut observation, 503, "Service Unavailable");
        };
        requests.render(&mut bytes);
        content_type = "text/plain; version=0.0.4; charset=utf-8";
        (bytes.len() as u64, Box::new(io::Cursor::new(bytes)))
    } else if let Some(name) = selection {
        let Ok(mut snapshot) =
            serde_json::from_reader::<_, serde_json::Value>(io::BufReader::new(status))
        else {
            return error(client, &mut observation, 503, "Service Unavailable");
        };
        let Some(fields) = snapshot.as_object_mut() else {
            return error(client, &mut observation, 503, "Service Unavailable");
        };
        fields.remove("merges");
        if let Some(name) = name {
            let Some(row) = fields
                .remove("feeds")
                .and_then(|mut rows| rows.as_object_mut()?.remove(name.as_str()))
            else {
                return error(client, &mut observation, 404, "Not Found");
            };
            fields.insert("name".into(), name.as_str().into());
            fields.insert("feed".into(), row);
        }
        let bytes = serde_json::to_vec(&snapshot).map_err(io::Error::other)?;
        (bytes.len() as u64, Box::new(io::Cursor::new(bytes)))
    } else {
        (status.metadata()?.len(), Box::new(status))
    };
    let headers = format!("HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nCache-Control: no-store\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n");
    observation.status(200);
    client.write_all(headers.as_bytes())?;
    while active() {
        let n = body.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        let mut chunk = &buffer[..n];
        while !chunk.is_empty() && active() {
            let sent = client.write(chunk)?;
            if sent == 0 {
                return Ok(());
            }
            chunk = &chunk[sent..];
        }
    }
    Ok(())
}

fn error(
    mut client: TcpStream,
    observation: &mut requests::Request,
    code: u16,
    status: &str,
) -> io::Result<()> {
    observation.status(code);
    client.write_all(
        format!(
            "HTTP/1.1 {code} {status}\r\nAllow: GET\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
        .as_bytes(),
    )
}

#[cfg(unix)]
fn log_sink() -> Option<File> {
    use std::os::fd::AsFd;
    // Never hold the process-wide stderr lock across a potentially stalled write.
    io::stderr()
        .as_fd()
        .try_clone_to_owned()
        .ok()
        .map(File::from)
}

#[cfg(not(unix))]
fn log_sink() -> Option<io::Stderr> {
    Some(io::stderr())
}

struct Logger {
    sender: Option<SyncSender<Vec<u8>>>,
    dropped: Arc<AtomicU64>,
    worker: JoinHandle<()>,
}

impl Logger {
    fn start(mut sink: Option<impl Write + Send + 'static>) -> io::Result<Self> {
        let (sender, receiver) = sync_channel::<Vec<u8>>(QUEUE);
        let dropped = Arc::new(AtomicU64::new(0));
        let failures = dropped.clone();
        let worker = thread::Builder::new()
            .name("events".into())
            .spawn(move || {
                for line in receiver {
                    if sink
                        .as_mut()
                        .is_none_or(|out| out.write_all(&line).is_err())
                    {
                        failures.fetch_add(1, Relaxed);
                    }
                }
            })?;
        Ok(Self {
            sender: Some(sender),
            dropped,
            worker,
        })
    }

    fn event(&self, event: &str, feed: Option<&str>, time: u64) {
        if event.is_empty()
            || event.len() > 64
            || !event
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
            || feed.is_some_and(|name| iprange_livedb::FeedName::new(name).is_err())
        {
            self.dropped.fetch_add(1, Relaxed);
            return;
        }
        let mut line = serde_json::json!({"event":event, "feed":feed, "time":time})
            .to_string()
            .into_bytes();
        line.push(b'\n');
        if self
            .sender
            .as_ref()
            .is_none_or(|tx| tx.try_send(line).is_err())
        {
            self.dropped.fetch_add(1, Relaxed);
        }
    }
}

impl Drop for Logger {
    fn drop(&mut self) {
        self.sender.take();
        // Drain healthy sinks. A blocked OS write can outlive the daemon.
        let until = Instant::now() + TICK;
        while !self.worker.is_finished() && Instant::now() < until {
            thread::sleep(Duration::from_millis(1));
        }
    }
}

#[cfg(test)]
mod tests;
