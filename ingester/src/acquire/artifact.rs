use super::*;
use crate::{
    catalog::{Artifact, Catalog},
    layout, store,
};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

mod job;
mod manager;
pub(crate) use manager::manager_failure;
mod round;

enum CachedFailure {
    MissingEnvironment,
    Manager,
    Storage(String),
    Transfer(String),
}

impl CachedFailure {
    fn capture(error: Error) -> Self {
        match error {
            Error::MissingEnvironment => Self::MissingEnvironment,
            Error::Artifact(ref e) if manager_failure(e) => Self::Manager,
            e if e.requires_recovery() => Self::Storage(e.to_string()),
            e => Self::Transfer(e.to_string()),
        }
    }

    fn replay(&self) -> Error {
        match self {
            Self::MissingEnvironment => Error::MissingEnvironment,
            Self::Manager => Error::Artifact(manager::error()),
            Self::Storage(message) => Error::Artifact(io::Error::other(message.clone())),
            Self::Transfer(message) => Error::ArtifactUnavailable(message.clone()),
        }
    }
}

/// A failed parent stays failed for this pass; cached older bytes are not substituted.
#[derive(Default)]
pub struct Session {
    parents: BTreeMap<FeedName, Result<PathBuf, CachedFailure>>,
    round: Option<round::Round>,
}
impl Session {
    pub(crate) fn parent(source: &Source) -> io::Result<Option<FeedName>> {
        artifact_url(source)
            .map(|url| reference(url).map(|(parent, _)| parent))
            .transpose()
    }

    pub fn fetch(
        &mut self,
        root: &mut Root,
        catalog: &Catalog,
        feed: FeedName,
        source: &Source,
        previous: Option<&Receipt>,
    ) -> Result<Outcome, Error> {
        let Some(url) = artifact_url(source) else {
            return super::fetch(root, feed, source, previous);
        };
        if source
            .roles
            .iter()
            .any(|r| matches!(r.as_str(), "asn" | "geoip"))
        {
            return Err(Error::ProviderOutsideScope);
        }
        let (parent, parts) = reference(url).map_err(|_| Error::UnsupportedInput)?;
        let definition = catalog
            .artifacts
            .get(&parent)
            .ok_or(Error::UnsupportedInput)?;
        let scheduled = self.round.is_some();
        let raw = self.raw(parent, definition, || download(root, parent, definition))?;
        store::artifact::accept(
            root,
            parent,
            feed,
            raw,
            &parts,
            previous,
            &Fetcher::for_source(source)?,
            scheduled,
        )
    }

    fn raw(
        &mut self,
        parent: FeedName,
        definition: &Artifact,
        transfer: impl FnOnce() -> Result<PathBuf, Error>,
    ) -> Result<&Path, Error> {
        if let Some(round) = &self.round {
            round.check(parent, definition)?;
        }
        let raw = self.parents.entry(parent).or_insert_with(|| {
            transfer()
                .and_then(|path| {
                    if let Some(round) = &self.round {
                        round.begin(&path)?;
                    }
                    Ok(path)
                })
                .map_err(CachedFailure::capture)
        });
        let raw = raw.as_ref().map_err(CachedFailure::replay)?;
        Ok(raw)
    }
}
fn artifact_url(source: &Source) -> Option<&str> {
    source.url.as_deref().filter(|u| {
        u.get(..11)
            .is_some_and(|s| s.eq_ignore_ascii_case("artifact://"))
    })
}
fn reference(url: &str) -> io::Result<(FeedName, Vec<String>)> {
    let (target, query) = url[11..]
        .split_once('?')
        .ok_or_else(|| io::Error::other("artifact parts missing"))?;
    let parent = if target.starts_with('/') {
        target.trim_matches('/')
    } else {
        target.split('/').next().unwrap_or_default()
    };
    let parent =
        FeedName::new(parent).map_err(|_| io::Error::other("invalid artifact identity"))?;
    let mut selected = None;
    for pair in query.split('#').next().unwrap_or_default().split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        if decode(key)? == "parts" && selected.is_none() {
            selected = Some(decode(value)?);
        }
    }
    let parts: Vec<_> = selected
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect();
    if parts.is_empty() {
        return Err(io::Error::other("artifact parts missing"));
    }
    Ok((parent, parts))
}
fn decode(value: &str) -> io::Result<String> {
    let mut out = Vec::new();
    let mut bytes = value.bytes();
    while let Some(b) = bytes.next() {
        out.push(match b {
            b'+' => b' ',
            b'%' => {
                let a = bytes.next().and_then(|b| (b as char).to_digit(16));
                let b = bytes.next().and_then(|b| (b as char).to_digit(16));
                match (a, b) {
                    (Some(a), Some(b)) => (a * 16 + b) as u8,
                    _ => return Err(io::Error::other("invalid artifact query escape")),
                }
            }
            other => other,
        });
    }
    String::from_utf8(out).map_err(|_| io::Error::other("invalid artifact query encoding"))
}
fn download(root: &Root, parent: FeedName, config: &Artifact) -> Result<PathBuf, Error> {
    if config.kind != "dronebl_buildzone" {
        return Err(Error::UnsupportedInput);
    }
    let url = config
        .rsync_url
        .as_deref()
        .filter(|u| u.starts_with("rsync://"))
        .ok_or(Error::UnsupportedInput)?;
    let password = std::env::var_os("DRONEBL_RSYNC_PASSWORD")
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var_os("RSYNC_PASSWORD").filter(|s| !s.is_empty()))
        .ok_or(Error::MissingEnvironment)?;
    let password = password
        .to_str()
        .filter(|s| !s.contains(['\n', '\r', '\0']))
        .ok_or(Error::UnsupportedInput)?;
    let directory = spool(root, parent)?;
    transfer(
        Path::new("rsync"),
        url,
        password,
        &directory,
        config.max_download_size,
        Duration::from_secs(300),
    )
}
fn spool(root: &Root, parent: FeedName) -> io::Result<PathBuf> {
    let directory = layout::directory(&root.path().join("spool"), "artifacts")?;
    layout::directory(&directory, parent.as_str())
}
fn body_limit(limit: u64) -> u64 {
    if limit == 0 {
        256 * 1024 * 1024
    } else {
        limit
    }
}
fn transfer(
    program: &Path,
    url: &str,
    password: &str,
    directory: &Path,
    limit: u64,
    timeout: Duration,
) -> Result<PathBuf, Error> {
    let limit = body_limit(limit);
    let url = url.trim_end_matches('/');
    let url = if url.ends_with("/buildzone") {
        url.to_owned()
    } else {
        format!("{url}/buildzone")
    };
    let job = job::Job::prepare(directory, password)?;
    let mut args: Vec<std::ffi::OsString> = [
        "-HaSz",
        "--timeout=300",
        "--no-links",
        "--no-specials",
        "--no-devices",
    ]
    .into_iter()
    .map(Into::into)
    .collect();
    args.push(format!("--max-size={limit}").into());
    let mut secret = std::ffi::OsString::from("--password-file=");
    secret.push(job.stage().join("password"));
    args.extend([
        secret,
        "--".into(),
        url.into(),
        job.stage().join("buildzone").into_os_string(),
    ]);
    manager::launch(&job, program, &args, timeout)?;
    job::started();
    let started = Instant::now();
    let (result, code) = loop {
        if let Some(outcome) = manager::query(&job)?.outcome()? {
            break outcome;
        }
        if started.elapsed() > timeout + Duration::from_secs(15) {
            job.stop()?;
            return Err(io::Error::other("artifact supervisor outcome uncertain").into());
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    job.stop()?;
    if result != "success" || code != 0 {
        let external =
            result == "timeout" || (result == "exit-code" && matches!(code, 5 | 10 | 12 | 30 | 35));
        if external {
            job.cleanup()?;
            return Err(Error::ArtifactUnavailable(
                "transfer failed or timed out".into(),
            ));
        }
        return Err(io::Error::other("artifact transfer failed with uncertain local I/O").into());
    }
    let source = job.stage().join("buildzone");
    let valid = match fs::symlink_metadata(&source) {
        Ok(meta) => meta.is_file() && meta.len() <= limit,
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
    };
    if !valid {
        job.cleanup()?;
        return Err(Error::ArtifactUnavailable(
            "missing, invalid or oversized body".into(),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&source, fs::Permissions::from_mode(0o600))?;
    }
    File::open(&source)?.sync_all()?;
    let path = job.parent().join("buildzone");
    fs::rename(source, &path)?;
    layout::sync_dir(job.parent())?;
    job::promoted();
    job.cleanup()?;
    Ok(path)
}
pub(super) fn recover(root: &Root) -> io::Result<()> {
    let path = root.path().join("spool/artifacts");
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Ok(meta) if meta.is_dir() => (),
        _ => return Err(io::Error::other("invalid artifact spool")),
    }
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        FeedName::new(entry.file_name().to_str().unwrap_or_default())
            .map_err(|_| io::Error::other("invalid artifact parent"))?;
        if !entry.file_type()?.is_dir() {
            return Err(io::Error::other("invalid artifact parent directory"));
        }
        job::recover(&entry.path())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
