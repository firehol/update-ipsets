//! Bounded HTTP downloads, accepted as a durable body/receipt pair.
use crate::layout::{sync_dir, Root};
use iprange_livedb::FeedName;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fmt,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
mod options;
mod validator;
use ureq::ResponseExt;
pub(crate) use validator::matches_source;
use validator::Prior;

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Policy {
    pub processor: Vec<crate::catalog::ProcessorStep>,
    pub history: Vec<u64>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Accepted {
    #[serde(flatten)]
    pub receipt: Receipt,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy: Option<Policy>,
}

pub const MAX_BODY_BYTES: u64 = 100 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    pub hash: String,
    pub stamp: u32,
    pub fetched_at: u64,
    /// Upstream validator, independent of the strictly increasing stamp.
    pub last_modified: Option<u64>,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Accepted {
        inbox: PathBuf,
        receipt: Receipt,
    },
    Unchanged,
    /// Retry after this Unix second; never block unrelated feeds waiting.
    ClockDeferred {
        previous_stamp: u32,
    },
}
#[derive(Debug)]
pub enum Error {
    PendingInbox,
    StaleStaging,
    InvalidUrl,
    Http(u16),
    Transport,
    UnexpectedNotModified,
    TooLarge,
    Timeout,
    InvalidClock,
    Io(io::Error),
    /// Rename happened; recovery must inspect the inbox before any retry.
    PublicationUncertain(io::Error),
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Http(status) => write!(f, "HTTP status {status}"),
            Self::Io(_) => f.write_str("download staging I/O failed"),
            Self::PublicationUncertain(_) => {
                f.write_str("inbox published with uncertain durability; recovery required")
            }
            other => write!(f, "{other:?}"),
        }
    }
}
impl std::error::Error for Error {}
impl Error {
    pub(crate) fn requires_recovery(&self) -> bool {
        matches!(
            self,
            Self::Io(_) | Self::PublicationUncertain(_) | Self::PendingInbox | Self::StaleStaging
        )
    }
}
impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

struct Acquired<R> {
    reader: R,
    reader_error: fn(io::Error) -> Error,
    fetched_at: u64,
    last_modified: Option<u64>,
    started: Instant,
}
#[derive(Default)]
pub(crate) struct Transfer {
    pub status: std::sync::atomic::AtomicU16,
    pub body_bytes: std::sync::atomic::AtomicU64,
}

pub struct Fetcher {
    pub(crate) transfer: Option<std::sync::Arc<Transfer>>,
    agent: ureq::Agent,
    max_bytes: u64,
    timeout: Duration,
    options: options::Options,
    config_digest: String,
    policy: Option<Policy>,
}
impl Default for Fetcher {
    fn default() -> Self {
        Self::new()
    }
}
pub(crate) fn response_error(e: io::Error) -> Error {
    if e.kind() == io::ErrorKind::TimedOut
        || matches!(
            e.get_ref().and_then(|v| v.downcast_ref::<ureq::Error>()),
            Some(ureq::Error::Timeout(_))
        )
    {
        Error::Timeout
    } else {
        Error::Transport
    }
}
impl Fetcher {
    pub fn new() -> Self {
        Self::with_limits(MAX_BODY_BYTES, TIMEOUT)
    }
    fn with_limits(max_bytes: u64, timeout: Duration) -> Self {
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .max_redirects(10)
            .http_status_as_error(false)
            .build();
        Self {
            transfer: None,
            agent: config.into(),
            max_bytes,
            timeout,
            options: options::Options::default(),
            config_digest: String::new(),
            policy: None,
        }
    }
    pub fn for_source(source: &crate::catalog::Source) -> Result<Self, Error> {
        Self::for_source_with_timeout(source, TIMEOUT)
    }
    pub(crate) fn for_source_with_timeout(
        source: &crate::catalog::Source,
        timeout: Duration,
    ) -> Result<Self, Error> {
        if timeout.is_zero() {
            return Err(Error::Timeout);
        }
        let mut fetcher = Self::with_limits(MAX_BODY_BYTES, timeout.min(TIMEOUT));
        if source
            .attributes
            .get("downloader")
            .is_some_and(|v| !matches!(v.as_str(), "" | "curl" | "http"))
        {
            return Err(Error::InvalidUrl);
        }
        fetcher.options = options::Options::parse(
            source
                .attributes
                .get("downloader_options")
                .map(String::as_str)
                .unwrap_or(""),
        );
        fetcher.options.no_validator = source
            .attributes
            .get("no_if_modified_since")
            .is_some_and(|v| !v.is_empty());
        // The serialized settings and expanded URL stay in memory only.
        let config = serde_json::to_vec(&(
            &source.url,
            &source.attributes,
            &source.processor,
            &source.ipv,
            &source.format,
            &source.roles,
            &source.history,
        ))
        .map_err(io::Error::other)?;
        fetcher.config_digest = crate::hash::hex(&Sha256::digest(config));
        if source.ipv.as_deref() == Some("ipv4") {
            fetcher.policy = Some(Policy {
                processor: source.processor.clone(),
                history: source.history.clone(),
            });
        }
        Ok(fetcher)
    }
    pub(crate) fn request_digest(&self, url: &str) -> String {
        let mut digest = Sha256::new();
        digest.update(self.config_digest.as_bytes());
        digest.update([0]);
        digest.update(url.as_bytes());
        crate::hash::hex(&digest.finalize())
    }
    /// The previous receipt must describe the last successfully applied update.
    /// Dispatch at most one acquisition per feed under the retained root lock.
    pub fn fetch(
        &self,
        root: &mut Root,
        feed: FeedName,
        url: &str,
        previous: Option<&Receipt>,
    ) -> Result<Outcome, Error> {
        self.fetch_shared(root, feed, url, previous)
    }
    pub(crate) fn fetch_shared(
        &self,
        root: &Root,
        feed: FeedName,
        url: &str,
        previous: Option<&Receipt>,
    ) -> Result<Outcome, Error> {
        let prior = Prior::load(root, feed, previous, self.request_digest(url))?;
        self.fetch_inner(root, feed, url, prior, unix_now, |_| Ok(()))
    }
    /// Provider publication owns its own component bindings. Always stage a
    /// successful body so that mixed changed and unchanged bundles can rebuild.
    pub(crate) fn fetch_component(
        &self,
        root: &Root,
        feed: FeedName,
        url: &str,
        last_modified: Option<u64>,
    ) -> Result<Outcome, Error> {
        self.fetch_inner(
            root,
            feed,
            url,
            Prior::component(last_modified),
            unix_now,
            |_| Ok(()),
        )
    }
    fn fetch_inner(
        &self,
        root: &Root,
        feed: FeedName,
        url: &str,
        prior: Prior<'_>,
        mut now: impl FnMut() -> Result<u64, Error>,
        checkpoint: impl FnMut(Point) -> io::Result<()>,
    ) -> Result<Outcome, Error> {
        let uri: ureq::http::Uri = url.parse().map_err(|_| Error::InvalidUrl)?;
        if !matches!(uri.scheme_str(), Some("http" | "https")) || uri.host().is_none() {
            return Err(Error::InvalidUrl);
        }
        let inbox = root.path().join("spool/inbox").join(feed.as_str());
        if exists(&inbox)? {
            return Err(Error::PendingInbox);
        }
        let staging_path = root.path().join("spool/fetch").join(feed.as_str());
        if exists(&staging_path)? {
            return Err(Error::StaleStaging);
        }
        let fetched_at = now()?;
        if let Some(prev) = prior.previous {
            if fetched_at <= u64::from(prev.stamp) {
                return Ok(Outcome::ClockDeferred {
                    previous_stamp: prev.stamp,
                });
            }
        }
        let started = Instant::now();
        let method = if self.options.method.is_empty() {
            if self.options.data.is_empty() {
                "GET".into()
            } else {
                "POST".into()
            }
        } else {
            self.options.method.to_uppercase()
        };
        let mut request = ureq::http::Request::builder()
            .method(method.as_str())
            .uri(url)
            .header("User-Agent", "update-ipsets")
            .header(
                "Referer",
                if self.options.referer.is_empty() {
                    "https://iplists.firehol.org/"
                } else {
                    &self.options.referer
                },
            );
        if !self.options.data.is_empty() {
            request = request.header("Content-Type", "application/x-www-form-urlencoded");
        }
        let validator = prior
            .last_modified
            .filter(|_| !self.options.no_validator && method == "GET");
        if let Some(modified) = validator {
            // httpdate panics outside its representable calendar range.
            if modified >= 253_402_300_800 {
                return Err(Error::InvalidClock);
            }
            let time = UNIX_EPOCH
                .checked_add(Duration::from_secs(modified))
                .ok_or(Error::InvalidClock)?;
            request = request.header("If-Modified-Since", httpdate::fmt_http_date(time));
        }
        let mut request = request
            .body(self.options.data.as_bytes())
            .map_err(|_| Error::InvalidUrl)?;
        for (key, value) in &self.options.headers {
            let key = ureq::http::HeaderName::from_bytes(key.as_bytes())
                .map_err(|_| Error::InvalidUrl)?;
            // Conditional headers are owned exclusively by the receipt protocol.
            if key == ureq::http::header::IF_MODIFIED_SINCE
                || key == ureq::http::header::IF_NONE_MATCH
            {
                continue;
            }
            let value = ureq::http::HeaderValue::from_str(value).map_err(|_| Error::InvalidUrl)?;
            request.headers_mut().insert(key, value);
        }
        if let Some(user) = self.options.user.as_ref().filter(|v| !v.is_empty()) {
            request.headers_mut().insert(
                ureq::http::header::AUTHORIZATION,
                ureq::http::HeaderValue::from_str(&options::basic(user))
                    .map_err(|_| Error::InvalidUrl)?,
            );
        }
        // A Last-Modified date for the first URI cannot validate a redirect target.
        let mut response = if validator.is_some() {
            let direct: ureq::Agent = ureq::Agent::config_builder()
                .timeout_global(Some(self.timeout))
                .max_redirects(0)
                .http_status_as_error(false)
                .build()
                .into();
            let response = direct
                .run(request.clone())
                .map_err(|e| response_error(e.into_io()))?;
            if matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
                request
                    .headers_mut()
                    .remove(ureq::http::header::IF_MODIFIED_SINCE);
                let remaining = self
                    .timeout
                    .checked_sub(started.elapsed())
                    .ok_or(Error::Timeout)?;
                let follow: ureq::Agent = ureq::Agent::config_builder()
                    .timeout_global(Some(remaining))
                    .max_redirects(10)
                    .http_status_as_error(false)
                    .build()
                    .into();
                let full = follow
                    .run(request)
                    .map_err(|e| response_error(e.into_io()))?;
                if full.status().as_u16() == 304 {
                    return Err(Error::UnexpectedNotModified);
                }
                full
            } else {
                response
            }
        } else {
            self.agent
                .run(request)
                .map_err(|e| response_error(e.into_io()))?
        };
        let status = response.status().as_u16();
        if let Some(stats) = &self.transfer {
            stats
                .status
                .store(status, std::sync::atomic::Ordering::Relaxed);
        }
        #[cfg(test)]
        eprintln!(
            "http {} {} conditional={}",
            feed.as_str(),
            status,
            validator.is_some()
        );
        if status == 304 {
            return if validator.is_some() {
                Ok(Outcome::Unchanged)
            } else {
                Err(Error::UnexpectedNotModified)
            };
        }
        if status != 200 {
            return Err(Error::Http(status));
        }
        let last_modified = response
            .headers()
            .get("Last-Modified")
            .filter(|_| response.get_uri() == &uri)
            .and_then(|h| h.to_str().ok())
            .and_then(|h| httpdate::parse_http_date(h).ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs());
        self.accept_inner(
            root,
            feed,
            prior,
            Acquired {
                reader: response.body_mut().as_reader(),
                reader_error: response_error,
                fetched_at,
                last_modified,
                started,
            },
            now,
            checkpoint,
        )
    }
    /// Accept a synthetic or artifact body through the same durable inbox protocol.
    pub fn accept(
        &self,
        root: &mut Root,
        feed: FeedName,
        reader: impl Read,
        previous: Option<&Receipt>,
    ) -> Result<Outcome, Error> {
        self.accept_shared(root, feed, reader, previous)
    }
    pub(crate) fn accept_shared(
        &self,
        root: &Root,
        feed: FeedName,
        reader: impl Read,
        previous: Option<&Receipt>,
    ) -> Result<Outcome, Error> {
        let prior = Prior::load(root, feed, previous, self.request_digest(""))?;
        self.accept_local(root, feed, reader, prior, None)
    }
    pub(crate) fn accept_component(
        &self,
        root: &Root,
        feed: FeedName,
        reader: impl Read,
        last_modified: Option<u64>,
    ) -> Result<Outcome, Error> {
        self.accept_local(root, feed, reader, Prior::default(), last_modified)
    }
    fn accept_local(
        &self,
        root: &Root,
        feed: FeedName,
        reader: impl Read,
        prior: Prior<'_>,
        last_modified: Option<u64>,
    ) -> Result<Outcome, Error> {
        self.accept_inner(
            root,
            feed,
            prior,
            Acquired {
                reader,
                reader_error: Error::Io,
                fetched_at: unix_now()?,
                last_modified,
                started: Instant::now(),
            },
            unix_now,
            |_| Ok(()),
        )
    }
    fn accept_inner(
        &self,
        root: &Root,
        feed: FeedName,
        prior: Prior<'_>,
        mut acquired: Acquired<impl Read>,
        mut now: impl FnMut() -> Result<u64, Error>,
        mut checkpoint: impl FnMut(Point) -> io::Result<()>,
    ) -> Result<Outcome, Error> {
        let inbox = root.path().join("spool/inbox").join(feed.as_str());
        if exists(&inbox)? {
            return Err(Error::PendingInbox);
        }
        let staging_path = root.path().join("spool/fetch").join(feed.as_str());
        if exists(&staging_path)? {
            return Err(Error::StaleStaging);
        }
        let mut staging = Staging::create(staging_path)?;
        let result = (|| {
            let mut body = create_file(&staging.path.join("body"))?;
            let reader = &mut acquired.reader;
            let mut hash = Sha256::new();
            let mut bytes = 0u64;
            let mut buffer = [0; 64 * 1024];
            loop {
                if acquired.started.elapsed() >= self.timeout {
                    return Err(Error::Timeout);
                }
                let length = reader.read(&mut buffer).map_err(acquired.reader_error)?;
                if length == 0 {
                    break;
                }
                bytes = bytes.checked_add(length as u64).ok_or(Error::TooLarge)?;
                if let Some(stats) = &self.transfer {
                    stats
                        .body_bytes
                        .store(bytes, std::sync::atomic::Ordering::Relaxed);
                }
                if bytes > self.max_bytes {
                    return Err(Error::TooLarge);
                }
                body.write_all(&buffer[..length])?;
                hash.update(&buffer[..length]);
            }
            let hash = crate::hash::hex(&hash.finalize());
            if prior.unchanged(&hash) {
                prior.refresh(acquired.last_modified)?;
                return Ok(Outcome::Unchanged);
            }
            let clock = now()?;
            let stamp = match select_stamp(
                acquired.last_modified.unwrap_or(acquired.fetched_at),
                prior.previous.map(|p| p.stamp),
                clock,
            )? {
                Some(stamp) => stamp,
                None => {
                    return Ok(Outcome::ClockDeferred {
                        previous_stamp: prior.previous.expect("only prior stamp can defer").stamp,
                    })
                }
            };
            body.sync_all()?;
            drop(body);
            checkpoint(Point::BodySynced)?;
            let receipt = Receipt {
                hash,
                stamp,
                fetched_at: acquired.fetched_at,
                last_modified: acquired.last_modified,
            };
            let mut record = create_file(&staging.path.join("receipt.json"))?;
            serde_json::to_writer(
                &mut record,
                &Accepted {
                    receipt: receipt.clone(),
                    policy: self.policy.clone(),
                },
            )
            .map_err(io::Error::other)?;
            record.write_all(b"\n")?;
            record.sync_all()?;
            drop(record);
            checkpoint(Point::ReceiptSynced)?;
            sync_dir(&staging.path)?;
            checkpoint(Point::DirectorySynced)?;
            // Under the retained root lock, no cooperating writer can occupy inbox.
            if exists(&inbox)? {
                return Err(Error::PendingInbox);
            }
            prior.stage(&receipt)?;
            fs::rename(&staging.path, &inbox)?;
            staging.published = true;
            checkpoint(Point::Renamed).map_err(Error::PublicationUncertain)?;
            sync_dir(inbox.parent().expect("inbox parent")).map_err(Error::PublicationUncertain)?;
            sync_dir(staging.path.parent().expect("staging parent"))
                .map_err(Error::PublicationUncertain)?;
            checkpoint(Point::ParentsSynced).map_err(Error::PublicationUncertain)?;
            Ok(Outcome::Accepted { inbox, receipt })
        })();
        if !staging.published {
            staging.cleanup()?;
        }
        result
    }
}
fn exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}
fn create_file(path: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}
fn unix_now() -> Result<u64, Error> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(|_| Error::InvalidClock)
}
pub(crate) fn select_stamp(
    source: u64,
    previous: Option<u32>,
    now: u64,
) -> Result<Option<u32>, Error> {
    if previous.is_some_and(|p| u64::from(p) >= now) {
        return Ok(None);
    }
    let lower = previous.map_or(0, |p| u64::from(p) + 1);
    u32::try_from(source.min(now).max(lower))
        .map(Some)
        .map_err(|_| Error::InvalidClock)
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Point {
    BodySynced,
    ReceiptSynced,
    DirectorySynced,
    Renamed,
    ParentsSynced,
}
struct Staging {
    path: PathBuf,
    published: bool,
}
impl Staging {
    fn create(path: PathBuf) -> Result<Self, Error> {
        fs::create_dir(&path).map_err(|e| {
            if e.kind() == io::ErrorKind::AlreadyExists {
                Error::StaleStaging
            } else {
                Error::Io(e)
            }
        })?;
        Ok(Self {
            path,
            published: false,
        })
    }
    fn cleanup(&self) -> io::Result<()> {
        for name in ["body", "receipt.json"] {
            match fs::remove_file(self.path.join(name)) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        fs::remove_dir(&self.path)?;
        sync_dir(self.path.parent().expect("staging parent"))
    }
}
#[cfg(test)]
mod tests;
