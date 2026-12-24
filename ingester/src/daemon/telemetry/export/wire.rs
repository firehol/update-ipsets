use super::{
    super::{seconds, LIMITS, STAGES},
    nanos, setting, Event, View,
};
use opentelemetry_proto::tonic::{
    collector::{
        logs::v1::ExportLogsServiceRequest, metrics::v1::ExportMetricsServiceRequest,
        trace::v1::ExportTraceServiceRequest,
    },
    common::v1::{any_value::Value, AnyValue, KeyValue},
    logs::v1::*,
    metrics::v1::*,
    resource::v1::Resource,
    trace::v1::*,
};
use std::sync::Arc;

fn attr(key: &str, value: Value) -> KeyValue {
    KeyValue {
        key: key.into(),
        value: Some(AnyValue { value: Some(value) }),
        ..Default::default()
    }
}
fn text(key: &str, value: &str) -> KeyValue {
    attr(key, Value::StringValue(value.into()))
}
fn resource() -> Resource {
    let mut attributes = Vec::new();
    let mut service = "update-ipsets-ingester".to_string();
    if let Some(fields) = setting("OTEL_RESOURCE_ATTRIBUTES") {
        for (k, v) in fields.split(',').filter_map(|s| s.split_once('=')) {
            if k.trim() == "service.name" {
                service = v.trim().into()
            } else {
                attributes.push(text(k.trim(), v.trim()));
            }
        }
    }
    attributes.push(text(
        "service.name",
        &setting("OTEL_SERVICE_NAME").unwrap_or(service),
    ));
    Resource {
        attributes,
        ..Default::default()
    }
}
fn attrs(e: &Event) -> Vec<KeyValue> {
    let mut fields = vec![text("event.name", &e.name)];
    if let Some(feed) = &e.feed {
        fields.push(text("feed.name", feed));
    }
    if let Some(error) = e.failure {
        // Use the same typed codes as the API. Never attach a raw diagnostic.
        if let Ok(value) = serde_json::to_value(error) {
            if let Some(code) = value["code"].as_str() {
                fields.push(text("error.type", code));
            }
            if let Some(status) = value["status"].as_i64() {
                fields.push(attr("http.response.status_code", Value::IntValue(status)));
            }
        }
    }
    if let Some(t) = &e.timing {
        for (key, value) in [
            ("attempt", t.attempt_us),
            ("acquisition", t.acquisition_us),
            ("processing", t.processing_us),
            ("publication", t.batch_publish_us),
            ("windows", t.windows_us),
        ] {
            if let Some(n) = value {
                fields.push(attr(
                    &format!("duration.{key}_us"),
                    Value::IntValue(n as i64),
                ));
            }
        }
    }
    fields
}
fn failed(e: &Event) -> bool {
    matches!(
        e.name.as_str(),
        "failed"
            | "unavailable"
            | "input_rejected"
            | "update_failed"
            | "recovery_failed"
            | "artifact_manager_unavailable"
            | "shared_failed"
    )
}
pub(super) fn logs(events: &[Arc<Event>]) -> ExportLogsServiceRequest {
    let log_records = events
        .iter()
        .map(|e| {
            let linked = e.id != [0; 24];
            LogRecord {
                time_unix_nano: e.end,
                observed_time_unix_nano: e.end,
                attributes: attrs(e),
                severity_number: if failed(e) { 17 } else { 9 },
                body: Some(AnyValue {
                    value: Some(Value::StringValue(e.name.clone())),
                }),
                trace_id: if linked { e.id[..16].to_vec() } else { vec![] },
                span_id: if linked { e.id[16..].to_vec() } else { vec![] },
                flags: u32::from(linked),
                ..Default::default()
            }
        })
        .collect();
    ExportLogsServiceRequest {
        resource_logs: vec![ResourceLogs {
            resource: Some(resource()),
            scope_logs: vec![ScopeLogs {
                log_records,
                ..Default::default()
            }],
            ..Default::default()
        }],
    }
}
pub(super) fn traces(events: &[Arc<Event>]) -> ExportTraceServiceRequest {
    let spans = events
        .iter()
        .map(|e| {
            let us = e
                .timing
                .as_ref()
                .and_then(|t| t.attempt_us)
                .unwrap_or_default();
            Span {
                trace_id: e.id[..16].to_vec(),
                span_id: e.id[16..].to_vec(),
                name: "feed.attempt".into(),
                start_time_unix_nano: e.end.saturating_sub(us.saturating_mul(1000)),
                end_time_unix_nano: e.end,
                attributes: attrs(e),
                kind: 1,
                flags: 1,
                status: Some(Status {
                    code: if failed(e) { 2 } else { 0 },
                    ..Default::default()
                }),
                ..Default::default()
            }
        })
        .collect();
    ExportTraceServiceRequest {
        resource_spans: vec![ResourceSpans {
            resource: Some(resource()),
            scope_spans: vec![ScopeSpans {
                spans,
                ..Default::default()
            }],
            ..Default::default()
        }],
    }
}
pub(super) fn metrics(v: &View) -> ExportMetricsServiceRequest {
    let mut metrics = Vec::new();
    let start = v.metrics.started_at.saturating_mul(1_000_000_000);
    let at = nanos();
    let point = |value: u64, attributes: Vec<KeyValue>| NumberDataPoint {
        attributes,
        time_unix_nano: at,
        start_time_unix_nano: start,
        value: Some(number_data_point::Value::AsInt(value as i64)),
        ..Default::default()
    };
    let mut push = |name: &str, data: metric::Data| {
        metrics.push(Metric {
            name: format!("update_ipsets_{name}"),
            data: Some(data),
            ..Default::default()
        })
    };
    let sum = |data_points| {
        metric::Data::Sum(Sum {
            data_points,
            aggregation_temporality: 2,
            is_monotonic: true,
        })
    };
    for (name, n) in v.gauges() {
        push(
            name,
            metric::Data::Gauge(Gauge {
                data_points: vec![point(n, vec![])],
            }),
        );
    }
    for (name, n) in v.counters() {
        push(name, sum(vec![point(n, vec![])]));
    }
    for (name, key, labels, values) in v.groups() {
        push(
            name,
            sum(labels
                .iter()
                .zip(values)
                .map(|(label, n)| point(*n, vec![text(key, label)]))
                .collect()),
        );
    }
    let data_points = STAGES
        .iter()
        .zip(&v.metrics.durations)
        .map(|(stage, h)| HistogramDataPoint {
            attributes: vec![text("stage", stage)],
            start_time_unix_nano: start,
            time_unix_nano: at,
            count: h.buckets.iter().sum(),
            explicit_bounds: LIMITS.map(seconds).to_vec(),
            bucket_counts: h.buckets.to_vec(),
            sum: Some(seconds(h.sum_us)),
            ..Default::default()
        })
        .collect();
    push(
        "duration_seconds",
        metric::Data::Histogram(Histogram {
            data_points,
            aggregation_temporality: 2,
        }),
    );
    ExportMetricsServiceRequest {
        resource_metrics: vec![ResourceMetrics {
            resource: Some(resource()),
            scope_metrics: vec![ScopeMetrics {
                metrics,
                ..Default::default()
            }],
            ..Default::default()
        }],
    }
}
