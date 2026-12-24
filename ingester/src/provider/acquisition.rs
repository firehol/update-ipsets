//! Component downloads reuse the feed receipt protocol in an isolated namespace.
use super::{publish, Family, Input, Manifest};
use crate::{
    catalog::Source,
    fetch::{self, Fetcher},
    layout::{directory, sync_dir, Root},
    store::files,
};
use iprange_livedb::FeedName;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Debug)]
pub enum Outcome {
    Applied(Manifest),
    Unchanged(Manifest),
    ClockDeferred(u32),
}
#[derive(Debug)]
pub enum Error {
    Unavailable,
    Acquisition(crate::acquire::Error),
    Rejected(io::Error),
    Recovery(io::Error),
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable | Self::Acquisition(_) => {
                f.write_str("provider acquisition unavailable")
            }
            Self::Rejected(e) => write!(f, "provider rejected: {e}"),
            Self::Recovery(_) => f.write_str("provider storage requires recovery"),
        }
    }
}
impl std::error::Error for Error {}
impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        if crate::extract::input_failure(&e).is_some() {
            Self::Rejected(e)
        } else {
            Self::Recovery(e)
        }
    }
}
impl Error {
    fn download(error: fetch::Error) -> Self {
        Self::Acquisition(crate::acquire::Error::Fetch(error))
    }
    pub fn requires_recovery(&self) -> bool {
        matches!(self, Self::Recovery(_))
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Acquisition {
    schema: u32,
    kind: String,
    inputs: Vec<Input>,
    attributes: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    requests: Vec<String>,
}
fn now() -> io::Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|x| x.as_secs())
        .map_err(io::Error::other)
}
fn inputs(source: &Source) -> io::Result<Vec<Input>> {
    super::validate(source).map_err(|_| super::invalid("invalid provider configuration"))?;
    if !super::is_provider(source) {
        return Err(super::invalid("provider role missing"));
    }
    if !source.provider_inputs.is_empty() {
        return Ok(source.provider_inputs.clone());
    }
    Ok(vec![Input {
        family: Family::Ipv4,
        url: source
            .url
            .clone()
            .ok_or_else(|| super::invalid("provider URL missing"))?,
        format: source
            .format
            .clone()
            .ok_or_else(|| super::invalid("provider format missing"))?,
    }])
}
pub(super) fn components(root: &Root, name: FeedName, count: usize) -> Vec<PathBuf> {
    (0..count)
        .map(|i| {
            root.path()
                .join("spool/provider-inputs")
                .join(name.as_str())
                .join(format!("component{i}/spool/inbox/body/body"))
        })
        .collect()
}
fn dated(url: &str, clock: u64) -> String {
    let date = httpdate::fmt_http_date(UNIX_EPOCH + Duration::from_secs(clock));
    let fields = date.split_whitespace().collect::<Vec<_>>();
    let month = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ]
    .iter()
    .position(|m| *m == fields[2])
    .unwrap()
        + 1;
    url.replace("{YYYY}", fields[3])
        .replace("{MM}", &format!("{month:02}"))
}
fn resolve(input: &Input) -> Result<String, Error> {
    let expanded = crate::acquire::expand(&input.url, |name| std::env::var(name).ok())
        .map_err(Error::Acquisition)?;
    if input.format != "caida_prefix2as" || expanded.ends_with(".gz") {
        return Ok(expanded);
    }
    if !expanded.ends_with('/') {
        return Err(Error::Unavailable);
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(30)))
        .build()
        .into();
    let mut response = agent
        .get(format!("{expanded}pfx2as-creation.log"))
        .call()
        .map_err(|e| {
            let cause = match e {
                ureq::Error::StatusCode(code) => fetch::Error::Http(code),
                other => fetch::response_error(other.into_io()),
            };
            Error::download(cause)
        })?;
    if response.status().as_u16() != 200 {
        return Err(Error::download(fetch::Error::Http(
            response.status().as_u16(),
        )));
    }
    let path = discovery_path(response.body_mut().as_reader())?;
    Ok(format!("{expanded}{path}"))
}
fn discovery_path(reader: impl Read) -> Result<String, Error> {
    const LIMIT: usize = 4 * 1024 * 1024;
    let mut bytes = Vec::with_capacity(LIMIT + 1);
    reader
        .take((LIMIT + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| Error::download(fetch::response_error(e)))?;
    if bytes.len() > LIMIT {
        return Err(super::invalid("CAIDA discovery limit").into());
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| Error::Unavailable)?;
    let path = text
        .lines()
        .rfind(|s| !s.trim().is_empty() && !s.trim_start().starts_with('#'))
        .and_then(|s| s.split_whitespace().last())
        .ok_or(Error::Unavailable)?;
    if path.starts_with('/')
        || path.contains([':', '?', '#', '\\', '%'])
        || path.split('/').any(|p| matches!(p, "" | "." | ".."))
    {
        return Err(Error::Unavailable);
    }
    Ok(path.to_owned())
}
/// Imports public HTTP inputs. No legacy/runtime credential files are opened.
pub fn ingest(root: &mut Root, name: FeedName, source: &Source) -> Result<Outcome, Error> {
    run(root, name, source, None)
}
/// Accept local fixture/cache bodies through the same durable acquisition protocol.
pub fn import_files(
    root: &mut Root,
    name: FeedName,
    source: &Source,
    paths: &[PathBuf],
) -> Result<Outcome, Error> {
    run(root, name, source, Some(paths))
}
fn run(
    root: &mut Root,
    name: FeedName,
    source: &Source,
    local: Option<&[PathBuf]>,
) -> Result<Outcome, Error> {
    super::recover(root)?;
    status(root, name, "running", now()?)?;
    let result = run_inner(root, name, source, local);
    let state = match &result {
        Ok(Outcome::Applied(_) | Outcome::Unchanged(_)) => "success",
        Ok(Outcome::ClockDeferred(_)) => "clock_deferred",
        Err(Error::Unavailable | Error::Acquisition(_)) => "unavailable",
        Err(Error::Rejected(_)) => "rejected",
        Err(Error::Recovery(_)) => return result,
    };
    status(root, name, state, now()?)?;
    result
}
fn run_inner(
    root: &mut Root,
    name: FeedName,
    source: &Source,
    local: Option<&[PathBuf]>,
) -> Result<Outcome, Error> {
    let prior = publish::current(root, name)?;
    let clock = now()?;
    if let Some(m) = &prior {
        if clock <= u64::from(m.stamp) {
            return Ok(Outcome::ClockDeferred(m.stamp));
        }
    }
    let all = directory(&root.path().join("spool"), "provider-inputs")?;
    let dir = directory(&all, name.as_str())?;
    let configured = inputs(source)?;
    if local.is_some_and(|p| p.len() != configured.len()) {
        return Err(super::invalid("provider component count mismatch").into());
    }
    let mut plan = Acquisition {
        schema: 1,
        kind: if source.roles.iter().any(|r| r == "asn") {
            "asn"
        } else {
            "geoip"
        }
        .into(),
        inputs: configured
            .into_iter()
            .map(|mut i| {
                i.url = dated(&i.url, clock);
                i
            })
            .collect(),
        attributes: source.attributes.clone(),
        requests: Vec::new(),
    };
    validate_plan(&plan).map_err(|_| super::invalid("invalid provider acquisition settings"))?;
    let locks = lock_components(&dir, plan.inputs.len())?;
    for lock in &locks {
        if lock.path().join("spool/inbox/body").try_exists()?
            || lock.path().join("spool/fetch/body").try_exists()?
        {
            return Err(io::Error::other("provider acquisition is unresolved").into());
        }
    }
    files::remove(&dir.join("settled.json"))?;
    files::json(&dir.join("acquisition.json"), &plan)?;
    let settings = settings_hash(root, name, &plan.kind, &plan.inputs)?;
    let compatible = prior
        .as_ref()
        .filter(|m| m.settings_hash == settings && m.kind == plan.kind);
    let mut receipts = Vec::new();
    for (i, input) in plan.inputs.iter().enumerate() {
        let subroot = &locks[i];
        let options = Source {
            attributes: plan.attributes.clone(),
            ..Source::default()
        };
        let feed = FeedName::new("body").unwrap();
        let outcome = if let Some(paths) = local {
            let fetcher = Fetcher::for_source(&options).map_err(Error::download)?;
            fetcher.accept_component(subroot, feed, File::open(&paths[i])?, None)
        } else {
            let started = Instant::now();
            let url = resolve(input)?;
            let remaining = Duration::from_secs(300).saturating_sub(started.elapsed());
            let fetcher =
                Fetcher::for_source_with_timeout(&options, remaining).map_err(Error::download)?;
            let request = fetcher.request_digest(&url);
            let validator = match compatible {
                Some(m) if m.inputs.get(i).is_some_and(|c| &c.input == input) => {
                    super::bundle::validator(root, name, m, i, &request)?
                }
                _ => None,
            };
            // Persist only the digest before accepting a body. A complete
            // interrupted acquisition can then replay without URL resolution.
            plan.requests.push(request);
            files::json(&dir.join("acquisition.json"), &plan)?;
            match fetcher.fetch_component(
                subroot,
                feed,
                &url,
                validator.as_ref().map(|(_, date)| *date),
            ) {
                Ok(fetch::Outcome::Unchanged) => {
                    let (file, modified) = validator.ok_or(Error::Unavailable)?;
                    fetcher.accept_component(subroot, feed, File::open(file)?, Some(modified))
                }
                other => other,
            }
        };
        match outcome {
            Ok(fetch::Outcome::Accepted { receipt, .. }) => receipts.push(receipt),
            Ok(_) => return Err(Error::Unavailable),
            Err(fetch::Error::TooLarge) => {
                return Err(super::invalid("provider acquired body limit").into())
            }
            Err(e) if e.requires_recovery() => return Err(Error::Recovery(io::Error::other(e))),
            Err(e) => return Err(Error::download(e)),
        }
    }
    let result = publish_acquired(root, name, plan, &receipts)?;
    if !matches!(result, Outcome::ClockDeferred(_)) {
        for lock in &locks {
            clear_component(lock)?;
        }
    }
    Ok(result)
}
fn publish_acquired(
    root: &mut Root,
    name: FeedName,
    plan: Acquisition,
    receipts: &[fetch::Receipt],
) -> Result<Outcome, Error> {
    let prior = publish::current(root, name)?;
    let clock = now()?;
    let source_stamp = receipts
        .iter()
        .map(|r| r.last_modified.unwrap_or(r.fetched_at))
        .max()
        .ok_or_else(|| io::Error::other("provider has no components"))?;
    let Some(stamp) = fetch::select_stamp(source_stamp, prior.as_ref().map(|m| m.stamp), clock)
        .map_err(io::Error::other)?
    else {
        return Ok(Outcome::ClockDeferred(prior.unwrap().stamp));
    };
    let paths = components(root, name, plan.inputs.len());
    let m = publish::publish(root, name, &plan.kind, plan.inputs, &paths, stamp)?;
    if prior.as_ref() == Some(&m) {
        settled(root, name, &m, "success")?;
        Ok(Outcome::Unchanged(m))
    } else {
        super::recovery::finish(root, name)?;
        Ok(Outcome::Applied(m))
    }
}
fn status(root: &Root, name: FeedName, state: &str, clock: u64) -> io::Result<()> {
    let state_dir = directory(root.path(), "data")?;
    let providers = directory(&state_dir, "providers")?;
    let dir = directory(&providers, name.as_str())?;
    let selected = if let Some(m) = publish::current(root, name)? {
        Some(serde_json::json!({
            "stats":super::bundle::stats(root,name,&m)?,
            "generation":m.generation, "stamp":m.stamp, "age_seconds":clock.saturating_sub(u64::from(m.stamp)),
            "ipv4":m.ipv4,"ipv6":m.ipv6,
        }))
    } else {
        None
    };
    files::json(
        &dir.join("attempt.json"),
        &serde_json::json!({"last_attempt":clock,"status":state,"selected":selected}),
    )
}
pub(super) fn interrupted(root: &Root, name: FeedName) -> io::Result<()> {
    let attempt = root
        .path()
        .join("data/providers")
        .join(name.as_str())
        .join("attempt.json");
    if attempt.try_exists()?
        && files::read_json::<serde_json::Value>(&attempt)?["status"] == "running"
    {
        status(root, name, "interrupted", now()?)?;
    }
    Ok(())
}
fn read_plan(dir: &Path) -> io::Result<Acquisition> {
    let plan: Acquisition = files::read_json(&dir.join("acquisition.json"))?;
    validate_plan(&plan)?;
    Ok(plan)
}
fn validate_plan(plan: &Acquisition) -> io::Result<()> {
    if plan.schema != 1
        || plan.requests.len() > plan.inputs.len()
        || !plan.requests.iter().all(|s| publish::digest_name(s))
        || plan.inputs.is_empty()
        || !matches!(plan.kind.as_str(), "asn" | "geoip")
    {
        return Err(io::Error::other("invalid provider acquisition journal"));
    }
    super::validate(&Source {
        roles: vec![plan.kind.clone()],
        provider_inputs: plan.inputs.clone(),
        ..Source::default()
    })
}
fn input_dir(root: &Root, name: FeedName) -> PathBuf {
    root.path()
        .join("spool/provider-inputs")
        .join(name.as_str())
}
pub(super) fn settings_hash(
    root: &Root,
    name: FeedName,
    kind: &str,
    inputs: &[Input],
) -> io::Result<String> {
    let plan = read_plan(&input_dir(root, name))?;
    if plan.kind != kind || plan.inputs != inputs {
        return Err(io::Error::other("provider acquisition settings mismatch"));
    }
    Ok(crate::hash::hex(&Sha256::digest(
        serde_json::to_vec(&plan.attributes).map_err(io::Error::other)?,
    )))
}
pub(super) fn requests(root: &Root, name: FeedName, m: &Manifest) -> io::Result<Vec<String>> {
    let plan = read_plan(&input_dir(root, name))?;
    if !plan.requests.is_empty() && plan.requests.len() != m.inputs.len() {
        return Err(io::Error::other("incomplete provider request identities"));
    }
    Ok(plan.requests)
}
fn check_settings(root: &Root, name: FeedName, m: &Manifest) -> io::Result<()> {
    publish::valid_manifest(name, m)?;
    let inputs: Vec<_> = m.inputs.iter().map(|c| c.input.clone()).collect();
    if settings_hash(root, name, &m.kind, &inputs)? != m.settings_hash {
        return Err(io::Error::other("provider acquisition settings changed"));
    }
    Ok(())
}

fn lock_components(dir: &Path, count: usize) -> io::Result<Vec<Root>> {
    (0..count)
        .map(|i| Root::open(&directory(dir, &format!("component{i}"))?))
        .collect()
}

fn inspect(dir: &Path) -> io::Result<()> {
    super::recovery::entries(
        dir,
        &[
            "acquisition.json",
            "acquisition.pending",
            "settled.json",
            "settled.pending",
        ],
        &["component0", "component1"],
    )?;
    for part in ["component0", "component1"] {
        let part = dir.join(part);
        if !part.try_exists()? {
            continue;
        }
        super::recovery::entries(&part, &[], &["spool", "run"])?;
        super::recovery::entries(&part.join("run"), &["ingester.lock"], &[])?;
        let spool = part.join("spool");
        super::recovery::entries(&spool, &[], &["inbox", "fetch"])?;
        for area in ["inbox", "fetch"] {
            let path = spool.join(area);
            super::recovery::entries(&path, &[], &["body"])?;
            super::recovery::entries(&path.join("body"), &["body", "receipt.json"], &[])?;
        }
    }
    Ok(())
}

// Withdraw the entire pair before unlinking individual files. A crash can
// leave an incomplete staging directory, never a torn accepted inbox.
fn clear_component(part: &Root) -> io::Result<()> {
    let spool = part.path().join("spool");
    let inbox = spool.join("inbox/body");
    let staging = spool.join("fetch/body");
    if inbox.try_exists()? {
        if staging.try_exists()? {
            return Err(io::Error::other("conflicting provider staging"));
        }
        fs::rename(&inbox, &staging)?;
    }
    sync_dir(&spool.join("fetch"))?;
    sync_dir(&spool.join("inbox"))?;
    if staging.try_exists()? {
        for file in ["body", "receipt.json"] {
            files::remove(&staging.join(file))?;
        }
        fs::remove_dir(&staging)?;
        sync_dir(&spool.join("fetch"))?;
    }
    Ok(())
}

fn receipts(locks: &[Root], expected: Option<&Manifest>) -> io::Result<Vec<fetch::Receipt>> {
    let mut result = Vec::new();
    for (i, lock) in locks.iter().enumerate() {
        let spool = lock.path().join("spool");
        let pair = spool.join("inbox/body");
        if !pair.try_exists()? {
            continue;
        }
        if spool.join("fetch/body").try_exists()? {
            return Err(io::Error::other("conflicting provider acquisition"));
        }
        let record = pair.join("receipt.json");
        let body = pair.join("body");
        let receipt: fetch::Receipt = files::read_json(&record)?;
        if publish::hash_file(&body)? != receipt.hash
            || expected.is_some_and(|m| m.inputs[i].hash != receipt.hash)
        {
            return Err(io::Error::other("provider component receipt mismatch"));
        }
        File::open(&body)?.sync_all()?;
        File::open(&record)?.sync_all()?;
        sync_dir(&pair)?;
        sync_dir(&spool.join("inbox"))?;
        sync_dir(&spool.join("fetch"))?;
        result.push(receipt);
    }
    Ok(result)
}
pub(super) fn lock_replay(root: &Root, name: FeedName, m: &Manifest) -> io::Result<Vec<Root>> {
    let dir = input_dir(root, name);
    inspect(&dir)?;
    check_settings(root, name, m)?;
    if dir.join("settled.json").try_exists()?
        && files::read_json::<Manifest>(&dir.join("settled.json"))? != *m
    {
        return Err(io::Error::other("provider settlement mismatch"));
    }
    let locks = lock_components(&dir, m.inputs.len())?;
    receipts(&locks, Some(m))?;
    Ok(locks)
}
pub(super) fn settled(root: &Root, name: FeedName, m: &Manifest, state: &str) -> io::Result<()> {
    let dir = input_dir(root, name);
    check_settings(root, name, m)?;
    status(root, name, state, now()?)?;
    files::json(&dir.join("settled.json"), m)?;
    Ok(())
}
pub(super) fn recover_inputs(root: &mut Root) -> io::Result<()> {
    let all = root.path().join("spool/provider-inputs");
    if !all.try_exists()? {
        return Ok(());
    }
    for entry in fs::read_dir(&all)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            return Err(io::Error::other("invalid provider acquisition namespace"));
        }
        let raw = entry.file_name();
        let name = FeedName::new(
            raw.to_str()
                .ok_or_else(|| io::Error::other("invalid provider name"))?,
        )
        .map_err(io::Error::other)?;
        let dir = entry.path();
        inspect(&dir)?;
        let marker = dir.join("settled.json");
        let plan = dir
            .join("acquisition.json")
            .try_exists()?
            .then(|| read_plan(&dir))
            .transpose()?;
        let count = plan.as_ref().map_or(0, |p| p.inputs.len());
        for i in count..2 {
            let spool = dir.join(format!("component{i}/spool"));
            if spool.join("inbox/body").try_exists()? || spool.join("fetch/body").try_exists()? {
                return Err(io::Error::other("provider component without acquisition"));
            }
        }
        if marker.try_exists()? {
            let m: Manifest = files::read_json(&marker)?;
            let locks = lock_replay(root, name, &m)?;
            sync_dir(&dir)?;
            for lock in &locks {
                if lock.path().join("spool/inbox/body").try_exists()? {
                    super::recovery::check_settlement(root, name, &m)?;
                    break;
                }
            }
            for lock in &locks {
                clear_component(lock)?;
            }
            continue;
        }
        let Some(plan) = plan else { continue };
        let locks = lock_components(&dir, count)?;
        let accepted = receipts(&locks, None)?;
        if accepted.len() != count {
            for lock in &locks {
                clear_component(lock)?;
            }
            continue;
        }
        match publish_acquired(root, name, plan, &accepted) {
            Ok(Outcome::Applied(_) | Outcome::Unchanged(_)) | Err(Error::Rejected(_)) => {
                for lock in &locks {
                    clear_component(lock)?;
                }
            }
            Ok(Outcome::ClockDeferred(_)) => status(root, name, "clock_deferred", now()?)?,
            Err(Error::Recovery(e)) => return Err(e),
            Err(Error::Unavailable | Error::Acquisition(_)) => {
                return Err(io::Error::other("provider replay unavailable"))
            }
        }
    }
    Ok(())
}

#[test]
fn discovery_rejects_overrun_and_nonrelative_paths() {
    let ending = b"\n2026 sample.gz\n";
    let log = |extra: u64| {
        io::repeat(b'#')
            .take(4 * 1024 * 1024 - ending.len() as u64 + extra)
            .chain(&ending[..])
    };
    assert_eq!(discovery_path(log(0)).unwrap(), "sample.gz");
    assert!(matches!(discovery_path(log(1)), Err(Error::Rejected(_))));
    for path in [
        "../other.gz",
        "/other.gz",
        "%2e%2e/other.gz",
        "https://example.invalid/other.gz",
    ] {
        assert!(matches!(
            discovery_path(path.as_bytes()),
            Err(Error::Unavailable)
        ));
    }
}

pub(crate) fn matches_source(m: &Manifest, source: &Source) -> io::Result<bool> {
    let configured = inputs(source)?;
    let kind = if source.roles.iter().any(|r| r == "asn") {
        "asn"
    } else {
        "geoip"
    };
    Ok(m.kind == kind
        && m.settings_hash
            == crate::hash::hex(&Sha256::digest(
                serde_json::to_vec(&source.attributes).map_err(io::Error::other)?,
            ))
        && configured.len() == m.inputs.len()
        && configured
            .iter()
            .zip(&m.inputs)
            .all(|(input, c)| input == &c.input))
}

#[test]
fn discovery_body_timeout_keeps_its_category() {
    struct Timeout;
    impl Read for Timeout {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::ErrorKind::TimedOut.into())
        }
    }
    assert!(matches!(
        discovery_path(Timeout),
        Err(Error::Acquisition(crate::acquire::Error::Fetch(
            fetch::Error::Timeout
        )))
    ));
}
