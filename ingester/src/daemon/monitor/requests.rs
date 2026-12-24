//! Finite route and result labels. Readers never wait on a scrape.
use super::super::telemetry::{seconds, LIMITS};
use std::{
    fmt::Write,
    sync::atomic::{AtomicU64, Ordering::Relaxed},
    time::Instant,
};

const ROUTES: [&str; 6] = [
    "/status",
    "/api/v1/status",
    "/api/v1/feeds",
    "/api/v1/feeds/{name}",
    "/metrics",
    "other",
];
const CODES: [u16; 6] = [200, 400, 404, 405, 431, 503];
#[derive(Default)]
struct Series {
    counts: [AtomicU64; 11],
    micros: AtomicU64,
}
pub(super) struct Requests([[Series; 6]; 6]);
impl Requests {
    pub fn new() -> Self {
        Self(Default::default())
    }
    pub fn begin(&self) -> Request<'_> {
        Request {
            all: self,
            route: 5,
            code: None,
            start: Instant::now(),
        }
    }
    pub fn render(&self, buf: &mut Vec<u8>) {
        let name = "http_server_request_duration_seconds";
        let mut out = format!("# TYPE {name} histogram\n");
        for (route, statuses) in ROUTES.iter().zip(&self.0) {
            for (code, series) in CODES.iter().zip(statuses) {
                let buckets = series.counts.each_ref().map(|n| n.load(Relaxed));
                if buckets.iter().all(|n| *n == 0) {
                    continue;
                }
                let method = if matches!(code, 400 | 405 | 431) {
                    "other"
                } else {
                    "GET"
                };
                let labels=format!("http_route=\"{route}\",http_request_method=\"{method}\",http_response_status_code=\"{code}\"");
                let mut count = 0;
                for (i, n) in buckets.iter().enumerate() {
                    count += n;
                    let le = LIMITS
                        .get(i)
                        .map_or_else(|| "+Inf".into(), |x| seconds(*x).to_string());
                    writeln!(out, "{name}_bucket{{{labels},le=\"{le}\"}} {count}").unwrap();
                }
                writeln!(
                    out,
                    "{name}_sum{{{labels}}} {}\n{name}_count{{{labels}}} {count}",
                    seconds(series.micros.load(Relaxed))
                )
                .unwrap();
            }
        }
        buf.extend_from_slice(out.as_bytes());
    }
}
pub(super) struct Request<'a> {
    all: &'a Requests,
    route: usize,
    code: Option<u16>,
    start: Instant,
}
impl Request<'_> {
    pub fn route(&mut self, path: &str) {
        self.route = if path.starts_with("/api/v1/feeds/") {
            3
        } else {
            ROUTES.iter().position(|r| *r == path).unwrap_or(5)
        };
    }
    pub fn status(&mut self, code: u16) {
        self.code = Some(code);
    }
}
impl Drop for Request<'_> {
    fn drop(&mut self) {
        let Some(index) = CODES.iter().position(|&n| Some(n) == self.code) else {
            return;
        };
        let series = &self.all.0[self.route][index];
        let us = self.start.elapsed().as_micros() as u64;
        series.micros.fetch_add(us, Relaxed);
        series.counts[LIMITS.partition_point(|&limit| limit < us)].fetch_add(1, Relaxed);
    }
}
