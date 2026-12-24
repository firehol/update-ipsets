//! Source acquisition dispatch, separate from durable body acceptance.
use crate::{
    catalog::Source,
    fetch::{self, Fetcher, Outcome, Receipt},
    layout::Root,
};
use iprange_livedb::FeedName;
use std::{fmt, io};
mod artifact;
pub(crate) use artifact::manager_failure;
pub use artifact::Session;
#[derive(Debug)]
pub enum Error {
    ProviderOutsideScope,
    MissingEnvironment,
    UnsupportedInput,
    BodyTooLarge,
    Fetch(fetch::Error),
    Artifact(io::Error),
    ArtifactUnavailable(String),
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ProviderOutsideScope => {
                f.write_str("provider mapping input is outside this milestone")
            }
            Self::MissingEnvironment => {
                f.write_str("source requires an unavailable environment value")
            }
            Self::UnsupportedInput => f.write_str("source acquisition is not yet supported"),
            Self::BodyTooLarge => f.write_str("static source exceeds body limit"),
            Self::Fetch(e) => e.fmt(f),
            Self::Artifact(e) => write!(f, "artifact acquisition: {e}"),
            Self::ArtifactUnavailable(e) => write!(f, "artifact unavailable: {e}"),
        }
    }
}
impl std::error::Error for Error {}
impl Error {
    pub(crate) fn requires_recovery(&self) -> bool {
        match self {
            Self::Artifact(_) => true,
            Self::Fetch(e) => e.requires_recovery(),
            _ => false,
        }
    }
}
impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self::Artifact(e)
    }
}
pub(crate) fn recover_artifacts(root: &Root) -> io::Result<()> {
    artifact::recover(root)
}

impl From<fetch::Error> for Error {
    fn from(e: fetch::Error) -> Self {
        Self::Fetch(e)
    }
}
pub fn fetch(
    root: &mut Root,
    feed: FeedName,
    source: &Source,
    previous: Option<&Receipt>,
) -> Result<Outcome, Error> {
    fetch_scheduled(root, feed, source, previous)
}

pub(crate) fn fetch_scheduled(
    root: &Root,
    feed: FeedName,
    source: &Source,
    previous: Option<&Receipt>,
) -> Result<Outcome, Error> {
    fetch_measured(root, feed, source, previous, None)
}
pub(crate) fn fetch_measured(
    root: &Root,
    feed: FeedName,
    source: &Source,
    previous: Option<&Receipt>,
    transfer: Option<std::sync::Arc<fetch::Transfer>>,
) -> Result<Outcome, Error> {
    if source
        .roles
        .iter()
        .any(|role| matches!(role.as_str(), "asn" | "geoip"))
    {
        return Err(Error::ProviderOutsideScope);
    }
    let mut fetcher = Fetcher::for_source(source)?;
    if !source.static_entries.is_empty() {
        let length = source
            .static_entries
            .iter()
            .try_fold(0usize, |sum, line| sum.checked_add(line.len() + 1))
            .ok_or(Error::BodyTooLarge)?;
        if length as u64 > fetch::MAX_BODY_BYTES {
            return Err(Error::BodyTooLarge);
        }
        let mut body = source.static_entries.join("\n");
        body.push('\n');
        return fetcher
            .accept_shared(root, feed, io::Cursor::new(body), previous)
            .map_err(Into::into);
    }
    let url = expand(
        source.url.as_deref().ok_or(Error::UnsupportedInput)?,
        |name| std::env::var(name).ok(),
    )?;
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err(Error::UnsupportedInput);
    }
    fetcher.transfer = transfer;
    fetcher
        .fetch_shared(root, feed, &url, previous)
        .map_err(Into::into)
}
pub(crate) fn expand(url: &str, lookup: impl Fn(&str) -> Option<String>) -> Result<String, Error> {
    let mut rest = url;
    let mut out = String::new();
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let tail = &rest[start + 2..];
        let end = tail.find('}').ok_or(Error::MissingEnvironment)?;
        let value = lookup(&tail[..end])
            .filter(|v| !v.is_empty())
            .ok_or(Error::MissingEnvironment)?;
        out.push_str(&value);
        rest = &tail[end + 1..];
    }
    out.push_str(rest);
    if out.contains("${") {
        return Err(Error::MissingEnvironment);
    }
    Ok(out)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn environment_expansion_is_injected_and_does_not_echo_values() {
        assert_eq!(
            expand("https://example.invalid/${KEY}", |_| Some("value".into())).unwrap(),
            "https://example.invalid/value"
        );
        assert!(matches!(
            expand("https://example.invalid/${KEY}", |_| None),
            Err(Error::MissingEnvironment)
        ));
        assert!(matches!(
            expand("https://example.invalid/${KEY}", |_| Some(
                "${OTHER}".into()
            )),
            Err(Error::MissingEnvironment)
        ));
    }
}
