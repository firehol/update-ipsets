use super::*;
use opentelemetry_proto::tonic::collector::{
    logs::v1::{
        logs_service_server::{LogsService, LogsServiceServer},
        *,
    },
    metrics::v1::{
        metrics_service_server::{MetricsService, MetricsServiceServer},
        *,
    },
    trace::v1::{
        trace_service_server::{TraceService, TraceServiceServer},
        *,
    },
};
use std::sync::mpsc::{channel, Sender};
use tonic::{Request, Response, Status};

pub(super) fn scrape(status: &Value) -> String {
    let addr = status["address"].as_str().unwrap();
    let mut stream = bounded(TcpStream::connect(addr).unwrap());
    write!(stream, "GET /metrics HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
    let mut body = String::new();
    stream.read_to_string(&mut body).unwrap();
    assert!(body.starts_with("HTTP/1.1 200"));
    assert!(body.contains("Content-Type: text/plain; version=0.0.4"));
    assert!(!body.contains(SENTINEL));
    body.split_once("\r\n\r\n").unwrap().1.into()
}

#[derive(Clone)]
struct Receiver<T>(Sender<T>);
macro_rules! collector {
    ($service:ident,$input:ty,$output:ty) => {
        #[tonic::async_trait]
        impl $service for Receiver<$input> {
            async fn export(&self, req: Request<$input>) -> Result<Response<$output>, Status> {
                self.0
                    .send(req.into_inner())
                    .map_err(|_| Status::unavailable("closed"))?;
                Ok(Response::new(Default::default()))
            }
        }
    };
}
collector!(
    LogsService,
    ExportLogsServiceRequest,
    ExportLogsServiceResponse
);
collector!(
    TraceService,
    ExportTraceServiceRequest,
    ExportTraceServiceResponse
);
collector!(
    MetricsService,
    ExportMetricsServiceRequest,
    ExportMetricsServiceResponse
);

const SAMPLE: &str = "  local: {ipv: ipv4, frequency: 0, static: [192.0.2.1]}";

#[test]
fn grpc_collector_receives_linked_logs_spans_and_opt_in_metrics() {
    use opentelemetry_proto::tonic::metrics::v1::metric::Data;
    let (lt, logs) = channel();
    let (tt, traces) = channel();
    let (mt, metrics) = channel();
    let listener = TcpListener::bind(BIND).unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let service = thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let stream = tokio_stream::wrappers::TcpListenerStream::new(
                    tokio::net::TcpListener::from_std(listener).unwrap(),
                );
                tonic::transport::Server::builder()
                    .add_service(LogsServiceServer::new(Receiver(lt)))
                    .add_service(TraceServiceServer::new(Receiver(tt)))
                    .add_service(MetricsServiceServer::new(Receiver(mt)))
                    .serve_with_incoming_shutdown(stream, async {
                        let _ = rx.await;
                    })
                    .await
                    .unwrap();
            })
    });
    let f = Fixture::new(SAMPLE);
    let mut daemon = Daemon(
        f.command()
            .args(["--status-bind", BIND])
            .env("UPDATE_IPSETS_OTEL_PROTOCOL", "grpc")
            .env("OTEL_EXPORTER_OTLP_ENDPOINT", format!("http://{address}"))
            .env("UPDATE_IPSETS_OTEL_METRICS", "1")
            .env("OTEL_METRIC_EXPORT_INTERVAL", "100")
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let done = daemon.observe(&f, |s| s["feeds"]["local"]["status"] == "applied");
    let spans = traces.recv_timeout(IO).unwrap();
    let span = &spans.resource_spans[0].scope_spans[0].spans[0];
    assert_eq!(
        span.end_time_unix_nano - span.start_time_unix_nano,
        done["feeds"]["local"]["timings"]["attempt_us"]
            .as_u64()
            .unwrap()
            * 1000
    );
    assert_eq!(span.trace_id.len(), 16);
    assert_eq!(span.span_id.len(), 8);
    poll("linked log", || {
        logs.try_recv().ok().and_then(|l| {
            l.resource_logs[0].scope_logs[0]
                .log_records
                .iter()
                .any(|r| r.trace_id == span.trace_id && r.span_id == span.span_id)
                .then_some(())
        })
    });
    poll("published histogram", || {
        let m = metrics.try_recv().ok()?;
        let data = &m.resource_metrics[0].scope_metrics[0]
            .metrics
            .iter()
            .find(|m| m.name == "update_ipsets_duration_seconds")?
            .data;
        let Some(Data::Histogram(h)) = data else {
            panic!()
        };
        let p = &h.data_points[0];
        assert_eq!(p.bucket_counts.iter().sum::<u64>(), p.count);
        (p.count == 1).then_some(())
    });
    assert!(scrape(&done).contains("update_ipsets_duration_seconds_count{stage=\"attempt\"} 1\n"));
    daemon.signal("-TERM");
    daemon.stop(&f);
    tx.send(()).unwrap();
    service.join().unwrap();
}

#[test]
fn collector_stall_cannot_block_publication_scrapes_or_shutdown() {
    let sink = Upstream::new();
    let f = Fixture::new(SAMPLE);
    let mut daemon = Daemon(
        f.command()
            .args(["--status-bind", BIND])
            .env(
                "OTEL_EXPORTER_OTLP_ENDPOINT",
                format!("http://{}", sink.0.local_addr().unwrap()),
            )
            .env("OTEL_EXPORTER_OTLP_TIMEOUT", "60000")
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let done = daemon.observe(&f, |s| s["feeds"]["local"]["status"] == "applied");
    let mut paths = Vec::new();
    let mut blocked = Vec::new();
    for _ in 0..2 {
        let (stream, headers) = sink.receive();
        paths.push(headers.lines().next().unwrap().to_string());
        blocked.push(stream);
    }
    paths.sort();
    assert_eq!(
        paths,
        ["POST /v1/logs HTTP/1.1", "POST /v1/traces HTTP/1.1"]
    );
    assert!(scrape(&done).contains("update_ipsets_running 1\n"));
    sink.assert_idle();
    let start = Instant::now();
    daemon.signal("-TERM");
    let stopped = daemon.stop(&f);
    assert!(start.elapsed() < IO);
    assert!(stopped["metrics"]["pending"][0].as_u64().unwrap() > 0);
}

#[test]
fn http_collector_rejection_and_disabled_exports_do_not_change_results() {
    use prost::Message;
    let sink = Upstream::new();
    let f = Fixture::new(SAMPLE);
    let mut daemon = Daemon(
        f.command()
            .args(["--status-bind", BIND])
            .env(
                "OTEL_EXPORTER_OTLP_LOGS_ENDPOINT",
                format!("http://{}/logs", sink.0.local_addr().unwrap()),
            )
            .env("OTEL_EXPORTER_OTLP_COMPRESSION", "gzip")
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let (mut stream, headers) = sink.receive();
    assert!(headers.starts_with("POST /logs HTTP/1.1"));
    assert!(headers
        .to_ascii_lowercase()
        .contains("content-encoding: gzip"));
    let length = headers
        .lines()
        .find_map(|s| {
            s.to_ascii_lowercase()
                .strip_prefix("content-length: ")?
                .parse::<usize>()
                .ok()
        })
        .unwrap();
    let mut buf = vec![0; length];
    stream.read_exact(&mut buf).unwrap();
    let mut raw = Vec::new();
    flate2::read::GzDecoder::new(&buf[..])
        .read_to_end(&mut raw)
        .unwrap();
    let data = ExportLogsServiceRequest::decode(raw.as_slice()).unwrap();
    assert!(!data.resource_logs[0].scope_logs[0].log_records.is_empty());
    let reply = ExportLogsServiceResponse {
        partial_success: Some(ExportLogsPartialSuccess {
            rejected_log_records: 1,
            error_message: SENTINEL.into(),
        }),
    }
    .encode_to_vec();
    write!(stream,"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/x-protobuf\r\nContent-Length: {}\r\n\r\n",reply.len()).unwrap();
    stream.write_all(&reply).unwrap();
    daemon.observe(&f, |s| s["feeds"]["local"]["status"] == "applied");
    daemon.signal("-TERM");
    let status = daemon.stop(&f);
    assert_eq!(status["metrics"]["dropped"][0], 1);
    assert_eq!(status["metrics"]["failures"][0], 1);
    let other = Upstream::new();
    let mut daemon = Daemon(
        f.command()
            .args(["--status-bind", BIND])
            .env("UPDATE_IPSETS_OTEL", "0")
            .env(
                "OTEL_EXPORTER_OTLP_ENDPOINT",
                format!("http://{}", other.0.local_addr().unwrap()),
            )
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let status = daemon.observe(&f, |s| s["phase"] == "running");
    assert!(scrape(&status).contains("update_ipsets_running 1\n"));
    daemon.signal("-TERM");
    daemon.stop(&f);
    other.assert_idle();
}
