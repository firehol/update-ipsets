//! A slow collector can consume only its own worker and bounded queue.
mod transport;
mod wire;

use super::{Failure, Timings, View};
use std::{
    env,
    fs::File,
    io::{BufReader, Read},
    path::Path,
    sync::{
        atomic::{AtomicU64, Ordering::Relaxed},
        mpsc::{self, SyncSender},
        Arc,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use transport::Client;
const SIGNALS: [&str; 3] = ["logs", "traces", "metrics"];
const CAPACITY: usize = 256;

#[derive(Default)]
struct Loss {
    dropped: AtomicU64,
    pending: AtomicU64,
    failed: AtomicU64,
}
struct Event {
    name: String,
    feed: Option<String>,
    end: u64,
    timing: Option<Timings>,
    id: [u8; 24],
    failure: Option<Failure>,
}
pub(super) struct Output {
    senders: [Option<SyncSender<Arc<Event>>>; 2],
    workers: Vec<thread::JoinHandle<()>>,
    losses: [Arc<Loss>; 3],
    stop: Arc<std::sync::atomic::AtomicBool>,
    seed: Option<[u8; 8]>,
    seq: AtomicU64,
}
fn setting(name: &str) -> Option<String> {
    env::var(name).ok().filter(|s| !s.trim().is_empty())
}
fn interval() -> Option<Duration> {
    let s = setting("UPDATE_IPSETS_OTEL_METRIC_INTERVAL")
        .or_else(|| setting("OTEL_METRIC_EXPORT_INTERVAL"))
        .unwrap_or_else(|| "10000".into());
    let ms = if let Some(sec) = s.strip_suffix('s').filter(|_| !s.ends_with("ms")) {
        sec.parse::<u64>().ok()?.checked_mul(1000)?
    } else {
        s.trim_end_matches("ms").parse().ok()?
    };
    (ms > 0).then(|| Duration::from_millis(ms))
}
fn enabled(signal: &str) -> bool {
    let flag = setting("UPDATE_IPSETS_OTEL")
        .unwrap_or_default()
        .to_ascii_lowercase();
    let upper = signal.to_ascii_uppercase();
    let off = |value: &str| matches!(value, "0" | "disabled" | "false" | "none");
    if off(&flag)
        || setting(&format!("OTEL_{upper}_EXPORTER")).is_some_and(|s| off(&s))
        || setting(&format!("UPDATE_IPSETS_OTEL_{upper}")).is_some_and(|s| off(&s))
    {
        return false;
    }
    let explicit = setting(&format!("OTEL_EXPORTER_OTLP_{upper}_ENDPOINT")).is_some();
    let generic = matches!(flag.as_str(), "1" | "true" | "enabled")
        || setting("OTEL_EXPORTER_OTLP_ENDPOINT").is_some();
    explicit
        || generic
            && (signal != "metrics"
                || setting("UPDATE_IPSETS_OTEL_METRICS")
                    .is_some_and(|s| matches!(s.as_str(), "1" | "enabled" | "true"))
                || setting("OTEL_METRICS_EXPORTER").as_deref() == Some("otlp"))
}
impl Output {
    pub fn start(root: &Path) -> Self {
        let mut output = Self {
            senders: Default::default(),
            workers: Vec::new(),
            losses: Default::default(),
            stop: Default::default(),
            seed: None,
            seq: AtomicU64::new(1),
        };
        for (i, signal) in SIGNALS.into_iter().enumerate() {
            if !enabled(signal) {
                continue;
            }
            if i == 1 {
                let mut seed = [0; 8];
                if File::open("/dev/urandom")
                    .and_then(|mut f| f.read_exact(&mut seed))
                    .is_err()
                {
                    output.losses[i].failed.fetch_add(1, Relaxed);
                    continue;
                }
                output.seed = Some(seed);
            }
            let (tx, rx) = mpsc::sync_channel::<Arc<Event>>(CAPACITY);
            let stop = output.stop.clone();
            let loss = output.losses[i].clone();
            let path = root.join("run/status.json");
            let task = thread::Builder::new()
                .name(format!("otlp-{signal}"))
                .spawn(move || {
                    let Some(client) = Client::new(signal) else {
                        loss.failed.fetch_add(1, Relaxed);
                        return;
                    };
                    if i == 2 {
                        let Some(period) = interval() else {
                            loss.failed.fetch_add(1, Relaxed);
                            return;
                        };
                        while !stop.load(Relaxed) {
                            thread::park_timeout(period);
                            if stop.load(Relaxed) {
                                break;
                            }
                            let view = File::open(&path).ok().and_then(|f| {
                                serde_json::from_reader::<_, View>(BufReader::new(f)).ok()
                            });
                            if let Some(v) = view {
                                if client.metrics(wire::metrics(&v)) != Some(0) {
                                    loss.failed.fetch_add(1, Relaxed);
                                }
                            }
                        }
                    } else {
                        while let Ok(event) = rx.recv() {
                            let mut events = vec![event];
                            events.extend(rx.try_iter().take(31));
                            let rejected = if i == 0 {
                                client.logs(wire::logs(&events))
                            } else {
                                client.traces(wire::traces(&events))
                            };
                            let count = events.len() as u64;
                            let rejected = rejected.unwrap_or(count).min(count);
                            if rejected > 0 {
                                loss.failed.fetch_add(1, Relaxed);
                                loss.dropped.fetch_add(rejected, Relaxed);
                            }
                            loss.pending.fetch_sub(count, Relaxed);
                        }
                    }
                });
            match task {
                Ok(worker) => {
                    output.workers.push(worker);
                    if i < 2 {
                        output.senders[i] = Some(tx);
                    }
                }
                Err(_) => {
                    output.losses[i].failed.fetch_add(1, Relaxed);
                }
            }
        }
        output
    }
    pub fn event(
        &self,
        name: &str,
        feed: Option<&str>,
        timing: Option<&Timings>,
        failure: Option<Failure>,
    ) {
        let trace = timing.is_some_and(|t| t.attempt_us.is_some()) && self.senders[1].is_some();
        if self.senders[0].is_none() && !trace {
            return;
        }
        let mut id = [0; 24];
        if let Some(seed) = self.seed.filter(|_| trace) {
            let seq = self.seq.fetch_add(1, Relaxed).to_be_bytes();
            id[..8].copy_from_slice(&seed);
            id[8..16].copy_from_slice(&seq);
            id[16..].copy_from_slice(&seq);
        }
        let event = Arc::new(Event {
            name: name.into(),
            feed: feed.map(str::to_owned),
            end: nanos(),
            timing: timing.cloned(),
            failure,
            id,
        });
        for (i, tx) in self.senders.iter().enumerate() {
            if i == 1 && !trace {
                continue;
            }
            let Some(tx) = tx else { continue };
            self.losses[i].pending.fetch_add(1, Relaxed);
            if tx.try_send(event.clone()).is_err() {
                self.losses[i].pending.fetch_sub(1, Relaxed);
                self.losses[i].dropped.fetch_add(1, Relaxed);
            }
        }
    }
    pub fn losses(&self) -> ([u64; 3], [u64; 3], [u64; 3]) {
        (
            self.losses.each_ref().map(|l| l.dropped.load(Relaxed)),
            self.losses.each_ref().map(|l| l.failed.load(Relaxed)),
            self.losses.each_ref().map(|l| l.pending.load(Relaxed)),
        )
    }
}
fn nanos() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64
}
impl Output {
    pub fn finish(&mut self) {
        self.senders = Default::default();
        self.stop.store(true, Relaxed);
        for w in &self.workers {
            w.thread().unpark();
        }
        let end = Instant::now() + Duration::from_millis(100);
        while self.workers.iter().any(|w| !w.is_finished()) && Instant::now() < end {
            thread::sleep(Duration::from_millis(1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_queues_report_exact_loss_without_blocking() {
        let (logs, rx) = mpsc::sync_channel(CAPACITY);
        let (traces, tx) = mpsc::sync_channel(1);
        let mut output = Output {
            senders: [Some(logs), Some(traces)],
            workers: vec![],
            losses: Default::default(),
            stop: Default::default(),
            seed: Some([42; 8]),
            seq: AtomicU64::new(1),
        };
        let t = Timings {
            attempt_us: Some(10),
            ..Default::default()
        };
        for _ in 0..CAPACITY + 10 {
            output.event("applied", Some("sample"), Some(&t), None);
        }
        assert_eq!(
            output.losses(),
            (
                [10, CAPACITY as u64 + 9, 0],
                [0; 3],
                [CAPACITY as u64, 1, 0]
            )
        );
        output.finish();
        assert_eq!(rx.iter().count(), CAPACITY);
        assert_eq!(tx.iter().count(), 1);
    }
}
