//! Writer-local totals travel with the status snapshot, including across API restarts.
mod export;
use super::{
    diagnostics::{Failure, Timings},
    schedule::ResultKind,
};
use serde::{Deserialize, Serialize};
use std::{fmt::Write, path::Path, sync::Mutex};

pub(super) const LIMITS: [u64; 10] = [
    1000, 5000, 10000, 50000, 100000, 500000, 1000000, 5000000, 30000000, 120000000,
];
const STAGES: [&str; 7] = [
    "attempt",
    "acquisition",
    "processing",
    "windows",
    "publication",
    "recovery",
    "merges",
];
const OUTCOMES: [&str; 6] = [
    "applied",
    "unchanged",
    "failed",
    "input_rejected",
    "unavailable",
    "clock_deferred",
];

#[derive(Default, Clone, Serialize, Deserialize)]
struct Histogram {
    // Each observation belongs to exactly one OTLP bucket. Prometheus needs prefix sums.
    buckets: [u64; 11],
    sum_us: u64,
}
impl Histogram {
    fn observe(&mut self, us: u64) {
        self.buckets[LIMITS.partition_point(|&limit| limit < us)] += 1;
        self.sum_us = self.sum_us.saturating_add(us);
    }
}

#[derive(Default, Clone, Serialize, Deserialize)]
pub(super) struct Metrics {
    started_at: u64,
    attempts: [u64; 6],
    durations: [Histogram; 7],
    published_feeds: u64,
    http_responses: [u64; 5],
    body_bytes: u64,
    dropped: [u64; 3],
    failures: [u64; 3],
    pending: [u64; 3],
}

pub(super) struct Telemetry {
    totals: Mutex<Metrics>,
    output: export::Output,
}
impl Telemetry {
    pub fn start(root: &Path) -> Self {
        Self {
            totals: Mutex::new(Metrics {
                started_at: super::now().unwrap_or_default(),
                ..Default::default()
            }),
            output: export::Output::start(root),
        }
    }
    pub fn finish(&mut self) {
        self.output.finish();
    }
    pub fn snapshot(&self) -> Metrics {
        let mut totals = self
            .totals
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        (totals.dropped, totals.failures, totals.pending) = self.output.losses();
        totals
    }
    pub fn download(&self, transfer: &crate::fetch::Transfer) {
        use std::sync::atomic::Ordering::Relaxed;
        let status = transfer.status.load(Relaxed);
        if status == 0 {
            return;
        }
        let mut totals = self.totals.lock().unwrap_or_else(|e| e.into_inner());
        let index = match status {
            200 => 0,
            304 => 1,
            400..=499 => 2,
            500..=599 => 3,
            _ => 4,
        };
        totals.http_responses[index] += 1;
        totals.body_bytes = totals
            .body_bytes
            .saturating_add(transfer.body_bytes.load(Relaxed));
    }
    pub fn duration(&self, stage: Stage, us: u64) {
        let mut totals = self.totals.lock().unwrap_or_else(|e| e.into_inner());
        let index = match stage {
            Stage::Publication(count) => {
                totals.published_feeds += count as u64;
                4
            }
            Stage::Recovery => 5,
            Stage::Merges => 6,
        };
        totals.durations[index].observe(us);
    }
    pub fn event(&self, label: &str, feed: Option<&str>) {
        self.output.event(label, feed, None, None);
    }
    pub fn settled(
        &self,
        name: &str,
        kind: ResultKind,
        timing: Option<&Timings>,
        failure: Option<Failure>,
        shared: bool,
    ) {
        let index = match kind {
            ResultKind::Applied => 0,
            ResultKind::Unchanged => 1,
            ResultKind::Failed => 2,
            ResultKind::Rejected => 3,
            ResultKind::Unavailable => 4,
            ResultKind::Deferred(_) => 5,
        };
        {
            let mut totals = self.totals.lock().unwrap_or_else(|e| e.into_inner());
            totals.attempts[index] += 1;
            if let Some(t) = timing {
                let stages = [
                    t.attempt_us.filter(|_| !shared),
                    t.acquisition_us,
                    t.processing_us,
                    t.windows_us,
                ];
                for (hist, value) in totals.durations.iter_mut().zip(stages) {
                    if let Some(us) = value {
                        hist.observe(us);
                    }
                }
            }
        }
        if shared {
            let mut child = timing.cloned().unwrap_or_default();
            child.attempt_us = None;
            self.output
                .event(kind.label(), Some(name), Some(&child), failure);
        } else {
            self.output.event(kind.label(), Some(name), timing, failure);
        }
    }
    pub fn parent(&self, name: &str, timing: Option<&Timings>, failed: bool) {
        if let Some(us) = timing.and_then(|t| t.attempt_us) {
            self.totals
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .durations[0]
                .observe(us);
            self.output.event(
                if failed {
                    "shared_failed"
                } else {
                    "shared_completed"
                },
                Some(name),
                timing,
                None,
            );
        }
    }
}
pub(super) enum Stage {
    Publication(usize),
    Recovery,
    Merges,
}

#[derive(Deserialize)]
struct View {
    metrics: Metrics,
    updated_at: u64,
    progress_at: u64,
    overdue_seconds: u64,
    dropped_logs: u64,
    active: Vec<String>,
    phase: String,
    last_known_at: Option<u64>,
}

impl View {
    fn gauges(&self) -> [(&'static str, u64); 8] {
        [
            ("heartbeat_timestamp_seconds", self.updated_at),
            ("export_pending_logs", self.metrics.pending[0]),
            ("export_pending_traces", self.metrics.pending[1]),
            ("progress_timestamp_seconds", self.progress_at),
            ("overdue_seconds", self.overdue_seconds),
            ("active_feeds", self.active.len() as u64),
            ("running", u64::from(self.phase == "running")),
            (
                "last_known_timestamp_seconds",
                self.last_known_at.unwrap_or(0),
            ),
        ]
    }
    fn counters(&self) -> [(&'static str, u64); 3] {
        [
            ("batch_published_feeds_total", self.metrics.published_feeds),
            ("source_http_body_bytes_total", self.metrics.body_bytes),
            ("dropped_logs_total", self.dropped_logs),
        ]
    }
    fn groups(&self) -> [(&'static str, &'static str, &'static [&'static str], &[u64]); 4] {
        const SIGNALS: &[&str] = &["logs", "traces", "metrics"];
        [
            (
                "source_http_responses_total",
                "status",
                &["200", "304", "4xx", "5xx", "other"],
                &self.metrics.http_responses,
            ),
            (
                "feed_attempts_total",
                "outcome",
                &OUTCOMES,
                &self.metrics.attempts,
            ),
            (
                "export_dropped_total",
                "signal",
                SIGNALS,
                &self.metrics.dropped,
            ),
            (
                "export_failures_total",
                "signal",
                SIGNALS,
                &self.metrics.failures,
            ),
        ]
    }
    fn render(&self) -> String {
        let mut text = String::with_capacity(12000);
        for (kind, items) in [
            ("gauge", &self.gauges()[..]),
            ("counter", &self.counters()[..]),
        ] {
            for (name, value) in items {
                writeln!(
                    text,
                    "# TYPE update_ipsets_{name} {kind}\nupdate_ipsets_{name} {value}"
                )
                .unwrap();
            }
        }
        for (name, key, labels, values) in self.groups() {
            writeln!(text, "# TYPE update_ipsets_{name} counter").unwrap();
            for (label, value) in labels.iter().zip(values) {
                writeln!(text, "update_ipsets_{name}{{{key}=\"{label}\"}} {value}").unwrap();
            }
        }
        let name = "update_ipsets_duration_seconds";
        writeln!(text, "# TYPE {name} histogram").unwrap();
        for (stage, hist) in STAGES.iter().zip(&self.metrics.durations) {
            let mut count = 0;
            for (i, n) in hist.buckets.iter().enumerate() {
                count += n;
                let bound = LIMITS
                    .get(i)
                    .map_or_else(|| "+Inf".into(), |us| seconds(*us).to_string());
                writeln!(
                    text,
                    "{name}_bucket{{stage=\"{stage}\",le=\"{bound}\"}} {count}"
                )
                .unwrap();
            }
            writeln!(
                text,
                "{name}_sum{{stage=\"{stage}\"}} {}\n{name}_count{{stage=\"{stage}\"}} {count}",
                seconds(hist.sum_us)
            )
            .unwrap();
        }
        text
    }
}
pub(super) fn seconds(us: u64) -> f64 {
    us as f64 / 1e6
}
pub(super) fn render(file: std::fs::File) -> Option<Vec<u8>> {
    let view: View = serde_json::from_reader(std::io::BufReader::new(file)).ok()?;
    Some(view.render().into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn histogram_includes_exact_bounds_and_overflow() {
        let mut h = Histogram::default();
        for n in [0, 1000, 1001, 120000001] {
            h.observe(n);
        }
        assert_eq!(h.buckets, [2, 1, 0, 0, 0, 0, 0, 0, 0, 0, 1]);
        assert_eq!(h.sum_us, 120002002);
    }
}
