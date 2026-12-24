//! Exercise the real CLI and its on-disk recovery protocol in private roots.
#![cfg(unix)]
#![forbid(unsafe_code)]

use serde_json::Value;
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    os::{
        fd::OwnedFd,
        unix::{fs::DirBuilderExt, net::UnixStream, process::ExitStatusExt},
    },
    path::PathBuf,
    process::{Child, Command, ExitStatus, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const LIMIT: Duration = Duration::from_secs(20);
const IO: Duration = Duration::from_secs(4);
const BIND: &str = "127.0.0.1:0";
const SENTINEL: &str = "private_fixture_marker";

fn poll<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(result) = check() {
            return result;
        }
        assert!(start.elapsed() < LIMIT, "timeout waiting for {what}");
        thread::sleep(Duration::from_millis(5));
    }
}

struct Fixture(PathBuf);
impl Fixture {
    fn new(sources: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "ingester-daemon-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        let fixture = Self(path);
        for dir in ["sources", "merges", "root"] {
            fs::create_dir(fixture.0.join(dir)).unwrap();
        }
        fixture.configure(sources);
        fixture
    }

    fn configure(&self, sources: &str) {
        fs::write(
            self.0.join("sources/test.yaml"),
            format!("sources:\n{sources}\n"),
        )
        .unwrap();
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_update-ipsets-ingester"));
        command
            .args(["daemon", "--config"])
            .arg(&self.0)
            .arg("--root")
            .arg(self.0.join("root"))
            .env("DAEMON_TEST_VALUE", SENTINEL)
            .env("NO_PROXY", "127.0.0.1")
            .env("no_proxy", "127.0.0.1")
            .stdout(Stdio::null());
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("OTEL_")
                || key.to_string_lossy().starts_with("UPDATE_IPSETS_OTEL")
            {
                command.env_remove(key);
            }
        }
        for key in ["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"] {
            command.env_remove(key);
        }
        command
    }

    fn start(&self) -> Daemon {
        let log = File::options()
            .create(true)
            .append(true)
            .open(self.0.join("events"))
            .unwrap();
        Daemon(
            self.command()
                .args(["--status-bind", BIND])
                .stderr(log)
                .spawn()
                .unwrap(),
        )
    }

    fn status(&self) -> Value {
        match fs::read_to_string(self.0.join("root/run/status.json")) {
            Ok(text) => {
                assert!(!text.contains(SENTINEL));
                serde_json::from_str(&text).unwrap()
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Value::Null,
            Err(e) => panic!("read status: {e}"),
        }
    }

    fn history(&self, name: &str) -> String {
        fs::read_to_string(self.0.join(format!("root/data/feeds/{name}/history.csv"))).unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Daemon(Child);
impl Daemon {
    fn running(&mut self) {
        assert_eq!(
            self.0.try_wait().unwrap(),
            None,
            "daemon exited unexpectedly"
        );
    }

    fn observe(&mut self, fixture: &Fixture, check: impl Fn(&Value) -> bool) -> Value {
        poll("daemon status", || {
            self.running();
            let status = fixture.status();
            check(&status).then_some(status)
        })
    }

    fn signal(&mut self, signal: &str) {
        self.running();
        assert!(Command::new("kill")
            .arg(signal)
            .arg(self.0.id().to_string())
            .status()
            .unwrap()
            .success());
    }

    fn exit(&mut self) -> ExitStatus {
        poll("daemon exit", || self.0.try_wait().unwrap())
    }

    fn stop(&mut self, fixture: &Fixture) -> Value {
        assert!(self.exit().success());
        let status = fixture.status();
        assert_eq!(status["phase"], "stopped");
        assert_eq!(status["active"], serde_json::json!([]));
        status
    }
}
impl Drop for Daemon {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) && self.0.kill().is_ok() {
            let _ = self.0.wait();
        }
    }
}

fn bounded(stream: TcpStream) -> TcpStream {
    stream.set_read_timeout(Some(IO)).unwrap();
    stream.set_write_timeout(Some(IO)).unwrap();
    stream
}

fn probe(status: &Value) -> Value {
    probe_route(status, "/status")
}
fn probe_route(status: &Value, path: &str) -> Value {
    let address: SocketAddr = status["address"].as_str().unwrap().parse().unwrap();
    assert!(address.ip().is_loopback());
    let mut stream = bounded(TcpStream::connect_timeout(&address, IO).unwrap());
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut response = String::new();
    stream
        .take(1024 * 1024)
        .read_to_string(&mut response)
        .unwrap();
    assert!(!response.contains(SENTINEL));
    assert!(response.starts_with("HTTP/1.1 200 "));
    serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap()
}

struct Upstream(TcpListener);
impl Upstream {
    fn new() -> Self {
        let listener = TcpListener::bind(BIND).unwrap();
        listener.set_nonblocking(true).unwrap();
        Self(listener)
    }

    fn source(&self, name: &str) -> String {
        format!("  {name}: {{ipv: ipv4, frequency: 120, url: 'http://{}/{name}/${{DAEMON_TEST_VALUE}}'}}", self.0.local_addr().unwrap())
    }

    fn request(&self) -> TcpStream {
        self.headers().0
    }
    fn headers(&self) -> (TcpStream, String) {
        let (stream, headers) = self.receive();
        assert!(headers.contains(SENTINEL));
        (stream, headers)
    }
    fn receive(&self) -> (TcpStream, String) {
        let stream = poll("feed request", || match self.0.accept() {
            Ok((socket, _)) => Some(socket),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => None,
            Err(e) => panic!("accept: {e}"),
        });
        stream.set_nonblocking(false).unwrap();
        let mut stream = bounded(stream);
        let mut request = vec![];
        let mut byte = [0];
        while !request.ends_with(b"\r\n\r\n") {
            assert!(request.len() < 8192);
            stream.read_exact(&mut byte).unwrap();
            request.push(byte[0]);
        }
        let headers = String::from_utf8(request).unwrap();
        (stream, headers)
    }

    fn assert_idle(&self) {
        assert_eq!(
            self.0.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }
}

fn reply(mut stream: TcpStream, status: &str, body: &str) {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
}

#[test]
fn parallel_requests_drain_under_term_and_keep_the_root_locked() {
    let a = Upstream::new();
    let b = Upstream::new();
    let f = Fixture::new(&format!("{}\n{}", a.source("alpha"), b.source("beta")));
    let mut daemon = f.start();
    // Neither response is released until both requests have reached their servers.
    let first = a.request();
    let second = b.request();
    let status = daemon.observe(&f, |s| s["active"].as_array().is_some_and(|v| v.len() == 2));
    let live = probe(&status);
    for name in ["alpha", "beta"] {
        assert_eq!(live["feeds"][name]["status"], "running");
    }
    let updated = live["updated_at"].as_u64().unwrap();
    assert!(live["progress_at"].is_number());
    let stalled = daemon.observe(&f, |s| {
        s["updated_at"].as_u64().is_some_and(|t| t > updated)
    });
    assert_eq!(stalled["progress_at"], live["progress_at"]);
    assert!(!f.start().exit().success());
    daemon.signal("-TERM");
    daemon.observe(&f, |s| s["phase"] == "stopping");
    reply(first, "200 OK", "192.0.2.1\n");
    reply(second, "200 OK", "192.0.2.2\n");
    let status = daemon.stop(&f);
    for name in ["alpha", "beta"] {
        let row = &status["feeds"][name];
        assert_eq!(row["status"], "applied");
        assert_eq!(
            row["next_due"].as_u64().unwrap() - row["last_success"].as_u64().unwrap(),
            121 * 60
        );
        assert_eq!(f.history(name).lines().count(), 2);
    }
}

#[test]
fn failed_fetch_is_isolated_and_restart_preserves_deadlines_until_configuration_changes() {
    let server = Upstream::new();
    let config = |ip| {
        format!(
            "{}\n  local: {{ipv: ipv4, frequency: 0, static: [{ip}]}}",
            server.source("remote")
        )
    };
    let f = Fixture::new(&config("192.0.2.1"));
    let mut daemon = f.start();
    reply(server.request(), "503 Unavailable", SENTINEL);
    let status = daemon.observe(&f, |s| {
        s["feeds"]["local"]["status"] == "applied" && s["feeds"]["remote"]["failures"] == 1
    });
    let live = probe(&status);
    let feeds = &live["feeds"];
    assert_eq!(feeds["local"].get("next_due"), Some(&Value::Null));
    assert_eq!(
        feeds["remote"]["error"],
        serde_json::json!({"code":"http","status":503})
    );
    for field in [
        "attempt_us",
        "processing_us",
        "acquisition_us",
        "windows_us",
        "batch_publish_us",
    ] {
        assert!(feeds["local"]["timings"][field].is_u64(), "{field}");
    }
    assert!(feeds["remote"]["timings"]["acquisition_us"].is_u64());
    assert!(feeds["remote"]["timings"].get("processing_us").is_none());
    let remote = &feeds["remote"];
    assert!(matches!(
        remote["status"].as_str(),
        Some("failed" | "unavailable")
    ));
    assert!(remote["next_due"].as_u64().unwrap() > remote["last_attempt"].as_u64().unwrap());
    daemon.signal("-INT");
    daemon.stop(&f);
    let history = f.history("local");
    let events = fs::read_to_string(f.0.join("events")).unwrap();
    assert!(!events.is_empty() && !events.contains(SENTINEL));
    assert!(events
        .lines()
        .any(|line| serde_json::from_str::<Value>(line)
            .is_ok_and(|event| event["event"].is_string())));

    // Cross a wall-clock tick so a repeated attempt cannot hide behind an equal timestamp.
    let last = feeds["local"]["last_attempt"].as_u64().unwrap();
    poll("next stamp", || {
        (SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
            > last)
            .then_some(())
    });
    let mut daemon = f.start();
    daemon.observe(&f, |s| s["phase"] == "running");
    daemon.signal("-TERM");
    let stopped = daemon.stop(&f);
    for name in ["local", "remote"] {
        for field in [
            "last_attempt",
            "last_success",
            "failures",
            "next_due",
            "error",
            "timings",
        ] {
            assert_eq!(
                stopped["feeds"][name][field], feeds[name][field],
                "{name}.{field}"
            );
        }
    }
    assert_eq!(f.history("local"), history);
    f.configure(&config("192.0.2.1, 192.0.2.2"));
    let mut daemon = f.start();
    daemon.observe(&f, |s| {
        s["feeds"]["local"]["status"] == "applied"
            && s["feeds"]["local"]["last_attempt"]
                .as_u64()
                .is_some_and(|v| v > last)
    });
    daemon.signal("-INT");
    daemon.stop(&f);
    assert_eq!(f.history("local").lines().count(), 3);
    assert!(f.history("local").lines().last().unwrap().ends_with(",2"));
    server.assert_idle();
}

#[test]
fn interrupted_accepted_download_replays_once_before_any_redispatch() {
    let server = Upstream::new();
    let f = Fixture::new(&server.source("pending"));
    let mut daemon = f.start();
    // Repetition gives the parent time to interrupt parsing with a tiny final set.
    reply(server.request(), "200 OK", &"192.0.2.7\n".repeat(200_000));
    let receipt = f.0.join("root/spool/inbox/pending/receipt.json");
    poll("accepted inbox", || {
        daemon.running();
        receipt.is_file().then_some(())
    });
    daemon.running();
    daemon.0.kill().unwrap();
    assert_eq!(daemon.exit().signal(), Some(9));
    let accepted: Value = serde_json::from_slice(&fs::read(&receipt).unwrap()).unwrap();
    for _ in 0..2 {
        let mut daemon = f.start();
        daemon.observe(&f, |s| {
            s["phase"] == "running"
                && s["feeds"]["pending"]["next_due"].is_number()
                && !receipt.exists()
        });
        daemon.signal("-TERM");
        daemon.stop(&f);
        server.assert_idle();
        let history = f.history("pending");
        assert_eq!(history.lines().count(), 2);
        let row = history.lines().last().unwrap();
        assert!(row.starts_with(&format!("{},", accepted["stamp"])));
        assert!(row.ends_with(",1"));
    }
}

#[test]
fn blocked_and_closed_log_streams_allow_progress_and_shutdown() {
    for blocked in [true, false] {
        let f = Fixture::new("  local: {ipv: ipv4, frequency: 0, static: [192.0.2.1]}");
        let (mut writer, reader) = UnixStream::pair().unwrap();
        let _hold_reader = if blocked {
            writer.set_nonblocking(true).unwrap();
            loop {
                let Err(e) = writer.write_all(&[0; 8192]) else {
                    continue;
                };
                assert_eq!(e.kind(), io::ErrorKind::WouldBlock);
                break;
            }
            writer.set_nonblocking(false).unwrap();
            Some(reader)
        } else {
            drop(reader);
            None
        };
        let mut daemon = Daemon(
            f.command()
                .stderr(Stdio::from(OwnedFd::from(writer)))
                .spawn()
                .unwrap(),
        );
        let live = daemon.observe(&f, |s| s["feeds"]["local"]["status"] == "applied");
        assert_eq!(probe(&live)["phase"], "running");
        daemon.signal("-INT");
        daemon.stop(&f);
    }
}

#[test]
fn one_shot_replacement_invalidates_static_success() {
    let original = "  local: {ipv: ipv4, frequency: 0, static: [192.0.2.1]}";
    let f = Fixture::new(original);
    let mut daemon = f.start();
    let status = daemon.observe(&f, |s| s["feeds"]["local"]["status"] == "applied");
    daemon.signal("-TERM");
    daemon.stop(&f);
    let last = status["feeds"]["local"]["last_success"].as_u64().unwrap();
    poll("next stamp", || {
        (SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
            > last)
            .then_some(())
    });
    f.configure("  local: {ipv: ipv4, frequency: 0, static: [192.0.2.2]}");
    assert!(Command::new(env!("CARGO_BIN_EXE_update-ipsets-ingester"))
        .args(["ingest-once", "--config"])
        .arg(&f.0)
        .arg("--root")
        .arg(f.0.join("root"))
        .args(["--feed", "local"])
        .output()
        .unwrap()
        .status
        .success());
    f.configure(original);
    let mut daemon = f.start();
    daemon.observe(&f, |s| {
        s["feeds"]["local"]["status"] == "applied"
            && s["feeds"]["local"]["last_success"]
                .as_u64()
                .is_some_and(|ts| ts > last)
    });
    daemon.signal("-TERM");
    daemon.stop(&f);
    assert_eq!(
        fs::read(f.0.join("root/data/feeds/local/raw")).unwrap(),
        b"192.0.2.1\n"
    );
    assert_eq!(f.history("local").lines().count(), 4);
}

#[test]
fn slow_first_feed_cannot_block_publication_of_a_ready_peer() {
    let slow = Upstream::new();
    let fast = Upstream::new();
    let f = Fixture::new(&format!(
        "{}\n{}",
        slow.source("alpha"),
        fast.source("beta")
    ));
    let mut daemon = f.start();
    let held = slow.request();
    reply(fast.request(), "200 OK", "192.0.2.1\n");
    daemon.observe(&f, |s| {
        s["feeds"]["beta"]["status"] == "applied" && s["feeds"]["alpha"]["status"] == "running"
    });
    reply(held, "503 Busy", "");
    daemon.observe(&f, |s| s["feeds"]["alpha"]["failures"] == 1);
    daemon.signal("-TERM");
    daemon.stop(&f);
    assert_eq!(f.history("beta").lines().count(), 2);
}

#[test]
fn parent_retry_provider_publication_and_static_jobs_share_a_round() {
    let server = Upstream::new();
    let f = Fixture::new(&format!(
        r#"  first: {{ipv: ipv4, frequency: 0, url: 'artifact://parent?parts=a'}}
  second: {{ipv: ipv4, frequency: 0, url: 'artifact://parent?parts=b'}}
  mapping:
    use: [asn]
    frequency: 60
    provider_inputs:
      - {{family: ipv4, url: 'http://{}/{}', format: iptoasn_combined_tsv}}
  z: {{ipv: ipv4, frequency: 0, static: [192.0.2.1]}}
artifacts:
  parent: {{frequency: 60, type: dronebl_buildzone, rsync_url: 'rsync://example.invalid/module'}}"#,
        server.0.local_addr().unwrap(),
        SENTINEL
    ));
    let mut daemon = Daemon(
        f.command()
            .env_remove("DRONEBL_RSYNC_PASSWORD")
            .env_remove("RSYNC_PASSWORD")
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut stream = server.request();
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder
        .write_all(b"1.0.0.0\t1.0.0.9\t64513\tZZ\tExample\n")
        .unwrap();
    let body = encoder.finish().unwrap();
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .unwrap();
    stream.write_all(&body).unwrap();
    let status = daemon.observe(&f, |s| s["feeds"]["z"]["status"] == "applied");
    daemon.signal("-TERM");
    daemon.stop(&f);
    assert_eq!(status["feeds"]["mapping"]["status"], "applied");
    assert!(f
        .0
        .join("root/data/providers/mapping/current.json")
        .exists());
    for name in ["first", "second"] {
        let row = &status["feeds"][name];
        assert_eq!(row["status"], "unavailable");
        assert_eq!(row["failures"], 1);
        assert_eq!(row["next_due"], status["feeds"]["first"]["next_due"]);
    }
}

#[test]
fn invalid_bind_schedule_and_missing_frequency_cannot_dispatch() {
    let f = Fixture::new("  sample: {ipv: ipv4, static: [192.0.2.1]}");
    assert!(!f
        .command()
        .args(["--status-bind", "0.0.0.0:0"])
        .output()
        .unwrap()
        .status
        .success());
    assert!(!f.start().exit().success());
    assert_eq!(f.status()["phase"], "failed");
    f.configure("  sample: {ipv: ipv4, frequency: 1, static: [192.0.2.1]}");
    let file = f.0.join("root/data/feeds/sample/schedule.json");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, b"{").unwrap();
    assert!(!f.start().exit().success());
    assert_eq!(fs::read(file).unwrap(), b"{");
    assert!(!f.0.join("root/data/feeds/sample/metadata.json").exists());
}

#[test]
fn conditional_restart_refreshes_deadline_without_another_history_row() {
    let server = Upstream::new();
    let f = Fixture::new(&server.source("sample"));
    let mut daemon = f.start();
    let mut first = server.request();
    let date = "Mon, 01 Jan 2024 00:00:00 GMT";
    write!(first,"HTTP/1.1 200 OK\r\nLast-Modified: {date}\r\nContent-Length: 10\r\nConnection: close\r\n\r\n192.0.2.1\n").unwrap();
    daemon.observe(&f, |s| s["feeds"]["sample"]["status"] == "applied");
    daemon.signal("-TERM");
    daemon.stop(&f);
    let history = f.history("sample");
    let file = f.0.join("root/data/feeds/sample/schedule.json");
    let mut state: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    state["row"]["next_due"] = 0.into();
    state["row"]["failures"] = 3.into();
    fs::write(file, serde_json::to_vec(&state).unwrap()).unwrap();
    let mut daemon = f.start();
    let (stream, headers) = server.headers();
    assert!(headers
        .to_ascii_lowercase()
        .contains(&format!("if-modified-since: {date}").to_ascii_lowercase()));
    reply(stream, "304 Not Modified", "");
    let status = daemon.observe(&f, |s| s["feeds"]["sample"]["status"] == "unchanged");
    daemon.signal("-TERM");
    daemon.stop(&f);
    let row = &status["feeds"]["sample"];
    assert_eq!(row["failures"], 0);
    assert_eq!(
        row["next_due"].as_u64().unwrap() - row["last_success"].as_u64().unwrap(),
        121 * 60
    );
    assert_eq!(history, f.history("sample"));
}

#[test]
fn daemon_merges_after_source_round_and_skips_identical_restart() {
    let f=Fixture::new("  add: {ipv: ipv4, frequency: 0, static: [192.0.2.1,192.0.2.2]}\n  remove: {ipv: ipv4, frequency: 0, static: [192.0.2.2]}");
    fs::write(
        f.0.join("merges/test.yaml"),
        "merges: {combined: {ipv: ipv4, sources: [add], exclude: [remove]}}",
    )
    .unwrap();
    for _ in 0..2 {
        let mut daemon = f.start();
        let status = daemon.observe(&f, |s| {
            s["phase"] == "running" && s["merges"]["combined"]["status"] == "ready"
        });
        assert_eq!(status["merges"]["combined"]["subtracted"][0], "remove");
        daemon.signal("-TERM");
        daemon.stop(&f);
        let text = f.history("combined");
        assert_eq!(text.lines().count(), 2);
        assert!(text.ends_with(",1,1\n"));
    }
}

#[test]
fn larger_publication_batch_stops_after_admitted_downloads() {
    let servers: Vec<_> = (0..5).map(|_| Upstream::new()).collect();
    let f = Fixture::new(
        &servers
            .iter()
            .enumerate()
            .map(|(i, s)| s.source(&format!("peer{i}")))
            .collect::<Vec<_>>()
            .join("\n"),
    );
    fs::write(f.0.join("runtime.yaml"), "runtime: {commit_batch_size: 8}").unwrap();
    let mut daemon = f.start();
    let held: Vec<_> = servers[..4].iter().map(Upstream::request).collect();
    daemon.observe(&f, |s| s["active"].as_array().is_some_and(|v| v.len() == 4));
    daemon.signal("-TERM");
    daemon.observe(&f, |s| s["phase"] == "stopping");
    for (index, stream) in held.into_iter().enumerate() {
        if index < 2 {
            reply(stream, "200 OK", "192.0.2.1\n");
        } else {
            reply(stream, "503 Busy", "");
        }
    }
    daemon.stop(&f);
    servers[4].assert_idle();
    let mut reader = iprange_livedb::LiveReader::open(
        f.0.join("root/data/central/ipv4.v4"),
        &iprange_livedb::CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(reader.info().unwrap().transaction_id, 2);
    for name in ["peer0", "peer1"] {
        assert!(reader.lookup_feed(name).unwrap().is_some());
    }
    reader.close().unwrap();
}

#[test]
fn publication_crosses_acquisition_waves_and_flushes_the_remainder() {
    use iprange_livedb::{CancellationToken, LiveReader};

    let servers: Vec<_> = (0..6).map(|_| Upstream::new()).collect();
    let f = Fixture::new(
        &servers
            .iter()
            .enumerate()
            .map(|(i, s)| s.source(&format!("peer{i}")))
            .collect::<Vec<_>>()
            .join("\n"),
    );
    fs::write(f.0.join("runtime.yaml"), "runtime: {commit_batch_size: 5}").unwrap();
    let mut daemon = f.start();
    for server in &servers[..4] {
        reply(server.request(), "200 OK", "192.0.2.1\n");
    }
    let fifth = servers[4].request();
    let last = servers[5].request();
    let central = f.0.join("root/data/central/ipv4.v4");
    assert!(!central.exists());
    reply(fifth, "200 OK", "192.0.2.2\n");
    daemon.observe(&f, |s| s["feeds"]["peer4"]["status"] == "applied");
    let token = CancellationToken::new();
    let mut pinned = LiveReader::open(&central, &token).unwrap();
    assert_eq!(pinned.info().unwrap().transaction_id, 2);
    for i in 0..5 {
        assert!(pinned.lookup_feed(&format!("peer{i}")).unwrap().is_some());
    }
    reply(last, "200 OK", "192.0.2.3\n");
    let done = daemon.observe(&f, |s| s["feeds"]["peer5"]["status"] == "applied");
    let metrics = scrape(&done);
    assert!(metrics.contains("update_ipsets_batch_published_feeds_total 6\n"));
    assert!(metrics.contains("update_ipsets_duration_seconds_count{stage=\"publication\"} 2\n"));
    assert!(metrics.contains("update_ipsets_feed_attempts_total{outcome=\"applied\"} 6\n"));
    assert!(metrics.contains("update_ipsets_source_http_body_bytes_total 60\n"));
    assert!(metrics.contains("update_ipsets_source_http_responses_total{status=\"200\"} 6\n"));
    assert!(!metrics.contains("peer"));
    assert!(pinned.lookup_feed("peer5").unwrap().is_none());
    let mut latest = LiveReader::open(&central, &token).unwrap();
    assert_eq!(latest.info().unwrap().transaction_id, 3);
    assert!(latest.lookup_feed("peer5").unwrap().is_some());
    latest.close().unwrap();
    pinned.close().unwrap();
    daemon.signal("-TERM");
    daemon.stop(&f);
}

#[test]
fn wrong_document_emits_a_bounded_warning_and_retries() {
    let server = Upstream::new();
    let f = Fixture::new(
        &server
            .source("remote")
            .replace("ipv: ipv4", "ipv: ipv4, processor: [{xml_tag: {tag: ip}}]"),
    );
    let mut daemon = f.start();
    reply(
        server.request(),
        "200 OK",
        "<!doctype html><html>private_fixture_marker</html>",
    );
    let status = daemon.observe(&f, |s| s["feeds"]["remote"]["status"] == "failed");
    let row = &status["feeds"]["remote"];
    assert_eq!(row["failures"], 1);
    assert_eq!(row["error"]["code"], "unexpected_html");
    assert!(row["next_due"].as_u64().unwrap() > row["last_attempt"].as_u64().unwrap());
    daemon.signal("-TERM");
    daemon.stop(&f);
    let events = fs::read_to_string(f.0.join("events")).unwrap();
    assert!(!events.contains(SENTINEL));
    assert!(events
        .lines()
        .any(|line| serde_json::from_str::<Value>(line)
            .is_ok_and(|e| e["event"] == "input_rejected" && e["feed"] == "remote")));
}

#[test]
fn recovered_rejection_keeps_the_weekly_deadline_across_restarts() {
    use sha2::{Digest, Sha256};
    let server = Upstream::new();
    let f = Fixture::new(
        &server
            .source("remote")
            .replace("ipv: ipv4", "ipv: ipv4, processor: [csv_column]"),
    );
    let mut daemon = f.start();
    reply(server.request(), "503 Unavailable", SENTINEL);
    daemon.observe(&f, |s| s["feeds"]["remote"]["failures"] == 1);
    daemon.signal("-TERM");
    daemon.stop(&f);
    let schedule = f.0.join("root/data/feeds/remote/schedule.json");
    let mut record: Value = serde_json::from_slice(&fs::read(&schedule).unwrap()).unwrap();
    let attempt = record["row"]["last_attempt"].as_u64().unwrap();
    record["row"]["status"] = "running".into();
    record["row"]["failure_since"] = 1.into();
    fs::write(schedule, serde_json::to_vec(&record).unwrap()).unwrap();
    let inbox = f.0.join("root/spool/inbox/remote");
    fs::create_dir_all(&inbox).unwrap();
    let body = b"<!--banner\ncontinued-->\n<!doctype\nhtml>";
    fs::write(inbox.join("body"), body).unwrap();
    let hash: String = Sha256::digest(body)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let receipt =
        serde_json::json!({"hash":hash,"stamp":attempt,"fetched_at":attempt,"last_modified":null});
    fs::write(
        inbox.join("receipt.json"),
        serde_json::to_vec(&receipt).unwrap(),
    )
    .unwrap();
    for expected in [1, 0] {
        let mut daemon = f.start();
        let status = daemon.observe(&f, |s| s["phase"] == "running");
        assert!(scrape(&status).contains(&format!(
            "update_ipsets_feed_attempts_total{{outcome=\"input_rejected\"}} {expected}\n"
        )));
        let row = &status["feeds"]["remote"];
        assert_eq!(row["failures"], 2);
        assert_eq!(row["next_due"], attempt + 604800);
        assert_eq!(row["error"]["code"], "unexpected_html");
        assert_eq!(row["status"], "failed");
        daemon.signal("-TERM");
        daemon.stop(&f);
        server.assert_idle();
    }
    let events = fs::read_to_string(f.0.join("events")).unwrap();
    assert_eq!(
        events
            .lines()
            .filter(|s| serde_json::from_str::<Value>(s)
                .is_ok_and(|e| e["event"] == "input_rejected" && e["feed"] == "remote"))
            .count(),
        1
    );
}

#[test]
fn separate_api_follows_writer_without_taking_its_lock() {
    use std::io::BufRead;
    let f = Fixture::new("  sample: {ipv: ipv4, frequency: 0, static: [192.0.2.1]}");
    let mut api = Daemon(
        Command::new(env!("CARGO_BIN_EXE_update-ipsets-ingester"))
            .args(["api", "--root"])
            .arg(f.0.join("root"))
            .args(["--bind", "127.0.0.1:0"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut address = String::new();
    std::io::BufReader::new(api.0.stdout.take().unwrap())
        .read_line(&mut address)
        .unwrap();
    assert!(!f.0.join("root/run/ingester.lock").exists());
    let endpoint = serde_json::json!({"address":address.trim()});
    let mut writer = Daemon(
        f.command()
            .args(["--status-bind", "off"])
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let live = writer.observe(&f, |s| s["feeds"]["sample"]["status"] == "applied");
    assert!(live.get("address").is_none());
    assert_eq!(probe(&endpoint)["feeds"]["sample"]["status"], "applied");
    for path in ["/api/v1/status", "/api/v1/feeds"] {
        assert_eq!(probe_route(&endpoint, path)["feeds"], live["feeds"]);
    }
    let one = probe_route(&endpoint, "/api/v1/feeds/sample");
    assert_eq!(one["feed"], live["feeds"]["sample"]);
    assert!(one["feed"]["timings"]["attempt_us"].is_u64());
    let metrics = scrape(&endpoint);
    assert!(metrics.contains("http_route=\"/api/v1/feeds/{name}\""));
    assert!(!metrics.contains("sample"));
    writer.signal("-TERM");
    writer.stop(&f);
    assert_eq!(probe(&endpoint)["phase"], "stopped");
    api.signal("-TERM");
    assert!(api.exit().success());
}

#[test]
fn failed_recovery_preserves_original_snapshot_age_across_retries() {
    let f = Fixture::new("  sample: {ipv: ipv4, frequency: 0, static: [192.0.2.1]}");
    let mut writer = f.start();
    writer.observe(&f, |s| s["feeds"]["sample"]["status"] == "applied");
    writer.signal("-TERM");
    let previous = writer.stop(&f);
    let parent = f.0.join("root/spool/artifacts/sample");
    fs::create_dir_all(&parent).unwrap();
    fs::write(
        parent.join("transfer.json"),
        br#"{"id":"0123456789abcdef0123456789abcdef"}"#,
    )
    .unwrap();
    for _ in 0..2 {
        let result = f
            .command()
            .env(
                "DBUS_SESSION_BUS_ADDRESS",
                "unix:path=/nonexistent/test-bus",
            )
            .env("XDG_RUNTIME_DIR", f.0.join("missing"))
            .output()
            .unwrap();
        assert!(!result.status.success());
        let status = f.status();
        assert_eq!(status["phase"], "failed");
        assert_eq!(status["failure"], "artifact_manager_unavailable");
        assert_eq!(status["last_known_at"], previous["updated_at"]);
        assert_eq!(status["feeds"], previous["feeds"]);
        assert_eq!(status["active"], serde_json::json!([]));
        assert!(parent.join("transfer.json").exists());
        assert!(!String::from_utf8_lossy(&result.stderr).contains(SENTINEL));
    }
}

#[test]
fn invalid_configuration_replaces_stale_running_status() {
    let f = Fixture::new("  sample: {ipv: ipv4, frequency: 0, static: [192.0.2.1]}");
    let mut writer = f.start();
    let previous = writer.observe(&f, |s| s["feeds"]["sample"]["status"] == "applied");
    writer.signal("-TERM");
    writer.stop(&f);
    fs::write(
        f.0.join("root/run/status.json"),
        serde_json::to_vec(&previous).unwrap(),
    )
    .unwrap();
    f.configure("  sample: [");
    assert!(!f.command().output().unwrap().status.success());
    let status = f.status();
    assert_eq!(status["failure"], "invalid_configuration");
    assert_eq!(status["phase"], "failed");
    assert_eq!(status["last_known_at"], previous["updated_at"]);
    assert_eq!(status["feeds"], previous["feeds"]);
}

#[path = "daemon/telemetry.rs"]
mod telemetry;
use telemetry::scrape;
