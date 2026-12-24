use super::setting;
use opentelemetry_proto::tonic::collector::{
    logs::v1::{
        logs_service_client::LogsServiceClient, ExportLogsServiceRequest, ExportLogsServiceResponse,
    },
    metrics::v1::{
        metrics_service_client::MetricsServiceClient, ExportMetricsServiceRequest,
        ExportMetricsServiceResponse,
    },
    trace::v1::{
        trace_service_client::TraceServiceClient, ExportTraceServiceRequest,
        ExportTraceServiceResponse,
    },
};
use prost::Message;
use std::time::Duration;
use tonic::transport::{Channel, ClientTlsConfig, Endpoint};

enum Transport {
    Http(ureq::Agent, String),
    Grpc(tokio::runtime::Runtime, Channel),
}
pub(super) struct Client {
    transport: Transport,
    headers: Vec<(String, String)>,
    gzip: bool,
    timeout: Duration,
}
macro_rules! send {
    ($name:ident,$request:ty,$response:ty,$client:ident,$rejected:ident) => {
        pub fn $name(&self, data: $request) -> Option<u64> {
            let response: Option<$response> = match &self.transport {
                Transport::Http(agent, url) => self.post(agent, url, data),
                Transport::Grpc(rt, channel) => rt.block_on(async {
                    let mut request = tonic::Request::new(data);
                    for (k, v) in &self.headers {
                        let key = tonic::metadata::MetadataKey::from_bytes(k.as_bytes()).ok()?;
                        let value = tonic::metadata::MetadataValue::try_from(v.as_str()).ok()?;
                        request.metadata_mut().insert(key, value);
                    }
                    let mut client = $client::new(channel.clone());
                    if self.gzip {
                        client = client.send_compressed(tonic::codec::CompressionEncoding::Gzip);
                    }
                    tokio::time::timeout(self.timeout, client.export(request))
                        .await
                        .ok()?
                        .ok()
                        .map(|r| r.into_inner())
                }),
            };
            response.and_then(|r| u64::try_from(r.partial_success.map_or(0, |p| p.$rejected)).ok())
        }
    };
}
impl Client {
    pub fn new(signal: &str) -> Option<Self> {
        let specific = |key: &str| {
            setting(&format!(
                "OTEL_EXPORTER_OTLP_{}_{key}",
                signal.to_ascii_uppercase()
            ))
        };
        let config =
            |key: &str| specific(key).or_else(|| setting(&format!("OTEL_EXPORTER_OTLP_{key}")));
        let protocol = setting("UPDATE_IPSETS_OTEL_PROTOCOL")
            .or_else(|| config("PROTOCOL"))
            .unwrap_or_else(|| "http/protobuf".into());
        let timeout = Duration::from_millis(
            config("TIMEOUT")
                .unwrap_or_else(|| "10000".into())
                .parse()
                .ok()?,
        );
        if timeout.is_zero() {
            return None;
        }
        let mut headers = Vec::new();
        if let Some(raw) = config("HEADERS") {
            for pair in raw.split(',') {
                let (k, v) = pair.split_once('=')?;
                headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
            }
        }
        let gzip = match config("COMPRESSION").as_deref() {
            None | Some("none") => false,
            Some("gzip") => true,
            _ => return None,
        };
        let ca = match config("CERTIFICATE") {
            Some(path) => Some(std::fs::read(path).ok()?),
            None => None,
        };
        let identity = match (config("CLIENT_CERTIFICATE"), config("CLIENT_KEY")) {
            (Some(cert), Some(key)) => Some((std::fs::read(cert).ok()?, std::fs::read(key).ok()?)),
            (None, None) => None,
            _ => return None,
        };
        let requires_tls = ca.is_some() || identity.is_some();
        let transport = match protocol.as_str() {
            "grpc" => {
                let url = config("ENDPOINT").unwrap_or_else(|| "http://127.0.0.1:4317".into());
                let mut endpoint = Endpoint::from_shared(url.clone())
                    .ok()?
                    .connect_timeout(timeout)
                    .timeout(timeout);
                if url.starts_with("https://") {
                    let mut tls = ClientTlsConfig::new();
                    tls = if let Some(pem) = ca {
                        tls.ca_certificate(tonic::transport::Certificate::from_pem(pem))
                    } else {
                        tls.with_webpki_roots()
                    };
                    if let Some((cert, key)) = identity {
                        tls = tls.identity(tonic::transport::Identity::from_pem(cert, key));
                    }
                    endpoint = endpoint.tls_config(tls).ok()?;
                } else if requires_tls || !url.starts_with("http://") {
                    return None;
                }
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .ok()?;
                let channel = {
                    let _guard = rt.enter();
                    endpoint.connect_lazy()
                };
                Transport::Grpc(rt, channel)
            }
            "http/protobuf" => {
                let url = specific("ENDPOINT").unwrap_or_else(|| {
                    let base = setting("OTEL_EXPORTER_OTLP_ENDPOINT")
                        .unwrap_or_else(|| "http://127.0.0.1:4318".into());
                    format!("{}/v1/{signal}", base.trim_end_matches('/'))
                });
                if !url.starts_with("http://") && !url.starts_with("https://") {
                    return None;
                }
                if requires_tls && !url.starts_with("https://") {
                    return None;
                }
                let mut tls = ureq::tls::TlsConfig::builder();
                if let Some(pem) = ca {
                    tls =
                        tls.root_certs(ureq::tls::RootCerts::new_with_certs(&certificates(&pem)?));
                }
                if let Some((cert, key)) = identity {
                    tls = tls.client_cert(Some(ureq::tls::ClientCert::new_with_certs(
                        &certificates(&cert)?,
                        ureq::tls::PrivateKey::from_pem(&key).ok()?,
                    )));
                }
                let agent = ureq::Agent::config_builder()
                    .tls_config(tls.build())
                    .timeout_global(Some(timeout))
                    .max_redirects(0)
                    .proxy(None)
                    .build()
                    .into();
                Transport::Http(agent, url)
            }
            _ => return None,
        };
        Some(Self {
            transport,
            gzip,
            headers,
            timeout,
        })
    }
    fn post<T: Message + Default>(
        &self,
        agent: &ureq::Agent,
        url: &str,
        data: impl Message,
    ) -> Option<T> {
        let mut request = agent.post(url).content_type("application/x-protobuf");
        for (k, v) in &self.headers {
            request = request.header(k.as_str(), v.as_str());
        }
        let mut body = data.encode_to_vec();
        if self.gzip {
            use std::io::Write;
            let mut encoder =
                flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            encoder.write_all(&body).ok()?;
            body = encoder.finish().ok()?;
            request = request.header("Content-Encoding", "gzip");
        }
        let mut response = request.send(body).ok()?;
        if response.status() != 200 {
            return None;
        }
        let body = response
            .body_mut()
            .with_config()
            .limit(65536)
            .read_to_vec()
            .ok()?;
        T::decode(body.as_slice()).ok()
    }
    send!(
        logs,
        ExportLogsServiceRequest,
        ExportLogsServiceResponse,
        LogsServiceClient,
        rejected_log_records
    );
    send!(
        traces,
        ExportTraceServiceRequest,
        ExportTraceServiceResponse,
        TraceServiceClient,
        rejected_spans
    );
    send!(
        metrics,
        ExportMetricsServiceRequest,
        ExportMetricsServiceResponse,
        MetricsServiceClient,
        rejected_data_points
    );
}

fn certificates(pem: &[u8]) -> Option<Vec<ureq::tls::Certificate<'static>>> {
    let mut list = Vec::new();
    for item in ureq::tls::parse_pem(pem) {
        if let ureq::tls::PemItem::Certificate(cert) = item.ok()? {
            list.push(cert);
        }
    }
    (!list.is_empty()).then_some(list)
}
