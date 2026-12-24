//! Transactional per-feed application, using v4 for every stored IP range.
#[path = "recover.rs"]
mod recovery;
pub use recovery::recover;
pub(crate) use recovery::recover_reporting;
pub(crate) mod artifact;
mod batch;
pub(crate) mod files;
mod ledger;
mod snapshot;
pub(crate) use batch::Batch;
pub(crate) use ledger::digest;
pub use snapshot::FeedSnapshot;
mod rejection;
pub use rejection::is_rejected;
pub(crate) use rejection::rejected_html;
pub(crate) mod sdk;
mod source;
mod windows;
pub(crate) use windows::build as windows_serial;
mod derived;
mod import;
mod workflow;
use crate::{
    catalog::{ProcessorStep, Source},
    fetch::Receipt,
    layout::Root,
    parse::{Counts, Parser},
};
pub use derived::refresh_merges;
pub use import::import_history;
use iprange_livedb::*;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, BufReader, Write},
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Identity {
    feed: String,
    stamp: u32,
    hash: String,
    #[serde(default)]
    policy_version: u8,
}
impl Identity {
    fn from_state(feed: FeedName, state: &FeedState) -> Self {
        Self {
            feed: feed.as_str().into(),
            stamp: state.receipt.stamp,
            hash: state.receipt.hash.clone(),
            policy_version: state.policy_version,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Intent {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    derived: bool,
    id: Identity,
    receipt: Receipt,
    #[serde(deserialize_with = "read_processors")]
    processors: Vec<ProcessorStep>,
    history: Vec<u64>,
    parent: Option<String>,
}
// M1 intents stored names only; preserve their meaning during recovery.
fn read_processors<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Vec<ProcessorStep>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum StoredStep {
        Name(String),
        Full(ProcessorStep),
    }
    Vec::<StoredStep>::deserialize(deserializer).map(|steps| {
        steps
            .into_iter()
            .map(|step| match step {
                StoredStep::Name(name) => ProcessorStep {
                    name,
                    args: BTreeMap::new(),
                },
                StoredStep::Full(step) => step,
            })
            .collect()
    })
}
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilterCounts {
    pub zero: u64,
    pub full_space: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeedState {
    pub alternate: bool,
    pub raw_available: bool,
    pub ledger_bytes: BTreeMap<String, u64>,
    #[serde(default)]
    pub observations: u64,
    pub receipt: Receipt,
    pub counts: Counts,
    #[serde(default)]
    pub filtered: FilterCounts,
    #[serde(default)]
    pub policy_version: u8,
    pub entries: u64,
    pub addresses: u64,
    pub added: u64,
    pub removed: u64,
    pub history: Vec<u64>,
    pub parent: Option<String>,
}
#[derive(Serialize, Deserialize)]
struct Journal {
    id: Identity,
    state: FeedState,
    appends: Vec<ledger::Append>,
}
struct Paths {
    feed: FeedName,
    dir: PathBuf,
    apply: PathBuf,
    current: PathBuf,
    alternate: bool,
    first: PathBuf,
    recent: PathBuf,
    central: PathBuf,
    inbox: PathBuf,
}
impl Paths {
    fn new(root: &Root, feed: FeedName) -> io::Result<Self> {
        let data = files::dir(root.path(), "data")?;
        let feeds = files::dir(&data, "feeds")?;
        let dir = files::dir(&feeds, feed.as_str())?;
        files::dir(&dir, "apply")?;
        files::dir(&data, "central")?;
        let mut paths = Self::at(root, feed, dir);
        if let Some(prior) = state(root, feed)? {
            // A crash after descriptor publication must resume on the same slot.
            let pending = paths.apply.join("intent.json");
            let published = pending.try_exists()?
                && files::read_json::<Intent>(&pending)?.id == Identity::from_state(feed, &prior);
            paths.alternate = prior.alternate == published;
            paths.current = paths.dir.join(snapshot::current(paths.alternate));
        }
        Ok(paths)
    }
    fn at(root: &Root, feed: FeedName, dir: PathBuf) -> Self {
        Self {
            feed,
            alternate: false,
            current: dir.join(snapshot::current(false)),
            first: dir.join("first_seen.ipv4.v4"),
            recent: dir.join("recent_removed.ipv4.v4"),
            inbox: root.path().join("spool/inbox").join(feed.as_str()),
            apply: dir.join("apply"),
            dir,
            central: root.path().join("data/central/ipv4.v4"),
        }
    }
}
pub fn state(root: &Root, feed: FeedName) -> io::Result<Option<FeedState>> {
    let path = root
        .path()
        .join("data/feeds")
        .join(feed.as_str())
        .join("metadata.json");
    if path.try_exists()? {
        files::read_json(&path).map(Some)
    } else {
        Ok(None)
    }
}
pub fn validate_source(source: &Source) -> io::Result<()> {
    if crate::provider::is_provider(source) {
        return Err(io::Error::other(
            "provider mappings require provider import",
        ));
    }
    if source.ipv.as_deref() != Some("ipv4") {
        return Err(io::Error::other("M1 requires an IPv4 source"));
    }
    crate::extract::Pipeline::new(&source.processor)?;
    for &minutes in &source.history {
        if minutes == 0
            || minutes % 1440 != 0
            || minutes.checked_mul(60).is_none_or(|s| s > u32::MAX as u64)
        {
            return Err(io::Error::other(
                "M1 history windows require positive whole days within timestamp range",
            ));
        }
    }
    Ok(())
}
/// Apply a previously accepted body. Recovery uses the persisted intent thereafter.
pub fn apply(
    root: &mut Root,
    feed: FeedName,
    source: &Source,
    diagnostics: &mut impl Write,
) -> io::Result<FeedState> {
    apply_serial(root, feed, source, diagnostics)
}

// Only the scheduler's writer calls this while workers stage other inboxes.
pub(crate) fn apply_serial(
    root: &Root,
    feed: FeedName,
    source: &Source,
    diagnostics: &mut impl Write,
) -> io::Result<FeedState> {
    let paths = Paths::new(root, feed)?;
    if paths.apply.join("done.json").try_exists()? {
        cleanup(&paths)?;
        return state(root, feed)?.ok_or_else(|| io::Error::other("completed feed state missing"));
    }
    let intent = source_intent(root, &paths, source)?;
    apply_intent(root, &paths, &intent, diagnostics)
}

fn source_intent(root: &Root, paths: &Paths, source: &Source) -> io::Result<Intent> {
    let feed = paths.feed;
    validate_source(source)?;
    if state(root, feed)?.is_some_and(|s| s.parent.is_some()) {
        return Err(io::Error::other("source name belongs to a derived feed"));
    }
    let intent_path = paths.apply.join("intent.json");
    let intent = if intent_path.try_exists()? {
        files::read_json(&intent_path)?
    } else {
        let crate::fetch::Accepted { receipt, policy } =
            files::read_json(&paths.inbox.join("receipt.json"))?;
        // A crash between inbox publication and the intent must preserve the
        // interpretation of the accepted input, even if the catalog changed.
        let policy = policy.unwrap_or_else(|| crate::fetch::Policy {
            processor: source.processor.clone(),
            history: source.history.clone(),
        });
        validate_source(&Source {
            processor: policy.processor.clone(),
            history: policy.history.clone(),
            ipv: Some("ipv4".into()),
            ..Default::default()
        })?;
        if state(root, feed)?.is_some_and(|s| s.receipt.stamp >= receipt.stamp) {
            return Err(io::Error::other("inbox does not advance applied feed"));
        }
        let intent = Intent {
            derived: false,
            id: Identity {
                feed: feed.as_str().into(),
                stamp: receipt.stamp,
                hash: receipt.hash.clone(),
                policy_version: 1,
            },
            receipt,
            processors: policy.processor,
            history: policy.history,
            parent: None,
        };
        files::json(&intent_path, &intent)?;
        intent
    };
    Ok(intent)
}
fn apply_intent(
    root: &Root,
    paths: &Paths,
    intent: &Intent,
    diagnostics: &mut impl Write,
) -> io::Result<FeedState> {
    let journal = prepare_intent(root, paths, intent, diagnostics)?;
    workflow::central(&[(paths, &journal)])?;
    checkpoint("central");
    finish_intent(paths, intent, journal)
}

fn prepare_intent(
    root: &Root,
    paths: &Paths,
    intent: &Intent,
    diagnostics: &mut impl Write,
) -> io::Result<Journal> {
    if paths.apply.join("rejected.json").try_exists()? {
        let reason = rejection::finish(paths)?;
        return Err(rejection::reported(&reason));
    }
    if intent.id.policy_version > 1 {
        return Err(io::Error::other("unsupported ingestion policy version"));
    }
    if intent.id.feed != paths.feed.as_str() {
        return Err(io::Error::other("apply intent belongs to another feed"));
    }
    let bytes = serde_json::to_vec(&intent.id).map_err(io::Error::other)?;
    sdk::recover_publication(&paths.current)?;
    let current_matches = if paths.current.try_exists()? {
        let r = sdk::check(ImmutableReader::open(&paths.current))?;
        decode_identity(sdk::check(r.metadata_json())?)?.as_ref() == Some(&intent.id)
    } else {
        false
    };
    if !current_matches {
        if intent.derived {
            derived::publish(root, paths, intent, &bytes)?;
        } else if intent.parent.is_some() {
            windows::publish(root, paths, intent, &bytes)?;
        } else {
            let body = paths.inbox.join("body");
            if ledger::digest(&body)?.1 != intent.receipt.hash {
                return Err(io::Error::other("inbox body checksum mismatch"));
            }
            if intent.id.policy_version != 0 && rejection::known(paths, intent)? {
                let reason = rejection::explanation(paths, intent)?;
                crate::log::line(
                    diagnostics,
                    format_args!("{}: {reason}", paths.feed.as_str()),
                );
                rejection::begin(paths, intent, &reason)?;
                return Err(rejection::reported(&reason));
            }
            let constructor = if intent.id.policy_version == 0 {
                Parser::legacy
            } else {
                Parser::new
            };
            let parser = constructor(
                BufReader::new(File::open(body)?),
                &intent.processors,
                paths.feed,
                &mut *diagnostics,
            )?;
            let rejected = std::cell::Cell::new(None);
            let mut source = source::Parsed::new(parser, paths.apply.join("parse.json"), &rejected);
            let result = source::publish(paths, intent, &bytes, &mut source, &rejected);
            drop(source);
            if intent.id.policy_version != 0
                && result
                    .as_ref()
                    .err()
                    .is_some_and(|e| crate::extract::input_failure(e).is_some())
            {
                let reason =
                    crate::extract::input_failure(result.as_ref().expect_err("checked error"))
                        .expect("checked input error");
                crate::log::line(
                    diagnostics,
                    format_args!("{}: {reason}", paths.feed.as_str()),
                );
                rejection::begin(paths, intent, reason)?;
                return Err(rejection::reported(reason));
            }
            result?;
        }
    }
    checkpoint("current");
    let current = sdk::check(ImmutableReader::open(&paths.current))?;
    let journal = workflow::first_seen(paths, intent, &current, &bytes)?;
    checkpoint("first_seen");
    for append in &journal.appends {
        ledger::apply(&paths.dir, &paths.apply, append)?;
    }
    crate::layout::sync_dir(&paths.dir)?;
    checkpoint("ledgers");
    if intent.parent.is_none() {
        if let Some(&minutes) = intent.history.iter().max() {
            workflow::recent(paths, intent, minutes, &bytes)?;
        }
    }
    checkpoint("recent");
    drop(current);
    Ok(journal)
}

fn finish_intent(paths: &Paths, intent: &Intent, journal: Journal) -> io::Result<FeedState> {
    if journal.state.alternate != paths.alternate {
        return Err(io::Error::other("publication slot mismatch"));
    }
    let descriptor = paths.dir.join("metadata.json");
    let already_visible = descriptor.try_exists()?
        && Identity::from_state(paths.feed, &files::read_json(&descriptor)?) == intent.id;
    if journal.state.raw_available && !already_visible {
        use sha2::{Digest, Sha256};
        use std::io::Read;
        let tmp = paths.dir.join("raw.tmp");
        let mut out = File::create(&tmp)?;
        let mut input = File::open(paths.inbox.join("body"))?;
        let mut digest = Sha256::new();
        let mut buf = [0; 65536];
        loop {
            let n = input.read(&mut buf)?;
            if n == 0 {
                break;
            }
            digest.update(&buf[..n]);
            out.write_all(&buf[..n])?;
        }
        if crate::hash::hex(&digest.finalize()) != journal.state.receipt.hash {
            return Err(io::Error::other("raw body changed during publication"));
        }
        out.sync_all()?;
        drop(out);
        fs::rename(tmp, paths.dir.join(journal.state.raw_file()))?;
        crate::layout::sync_dir(&paths.dir)?;
    }
    checkpoint("raw");
    if !already_visible {
        files::json(&descriptor, &journal.state)?;
    } else if journal.state.raw_available
        && ledger::digest(&paths.dir.join(journal.state.raw_file()))?.1
            != journal.state.receipt.hash
    {
        return Err(io::Error::other("published raw body checksum mismatch"));
    }
    checkpoint("feed_state");
    files::json(&paths.apply.join("done.json"), &intent.id)?;
    checkpoint("done");
    cleanup(paths)?;
    Ok(journal.state)
}
fn decode_identity(bytes: Option<Vec<u8>>) -> io::Result<Option<Identity>> {
    bytes
        .map(|b| serde_json::from_slice(&b).map_err(io::Error::other))
        .transpose()
}
fn cleanup(paths: &Paths) -> io::Result<()> {
    let id: Identity = files::read_json(&paths.apply.join("done.json"))?;
    let state: FeedState = files::read_json(&paths.dir.join("metadata.json"))?;
    if id.feed != paths.feed.as_str()
        || id.stamp != state.receipt.stamp
        || id.hash != state.receipt.hash
    {
        return Err(io::Error::other("cleanup identity mismatch"));
    }
    // Already-open descriptors remain usable after these names are retired.
    files::remove(&paths.dir.join(snapshot::current(!state.alternate)))?;
    files::remove(&paths.dir.join(snapshot::raw(!state.alternate)))?;
    if paths.inbox.try_exists()? {
        if paths.inbox.join("receipt.json").try_exists()? {
            let receipt: Receipt = files::read_json(&paths.inbox.join("receipt.json"))?;
            if receipt != state.receipt {
                return Err(io::Error::other("pending inbox changed during cleanup"));
            }
            files::remove(&paths.inbox.join("body"))?;
            checkpoint("cleanup.body");
            files::remove(&paths.inbox.join("receipt.json"))?;
            checkpoint("cleanup.receipt");
        } else if fs::read_dir(&paths.inbox)?.next().is_some() {
            return Err(io::Error::other("unowned inbox contents during cleanup"));
        }
        fs::remove_dir(&paths.inbox)?;
        crate::layout::sync_dir(paths.inbox.parent().expect("inbox parent"))?;
    }
    for name in [
        "parse.json",
        "filter.json",
        "filter.pending",
        "reason.json",
        "reason.pending",
        "journal.json",
        "retention.rows",
        "history.rows",
        "changesets.rows",
        "history.csv.batch",
        "changesets.csv.batch",
        "retention.csv.batch",
        "removals.ipv4.v4",
        "removals.ipv4.v4.readers",
        "removals.ipv4.creation.json",
        "parse.pending",
        "journal.pending",
        "retention.pending",
        "history.pending",
        "changesets.pending",
        "removals.ipv4.creation.pending",
        "intent.pending",
        "done.pending",
        "intent.json",
    ] {
        match fs::remove_file(paths.apply.join(name)) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
        }
    }
    // Keep the durable completion marker until all other removals are durable.
    crate::layout::sync_dir(&paths.apply)?;
    files::remove(&paths.apply.join("done.json"))?;
    fs::remove_dir(&paths.apply)?;
    crate::layout::sync_dir(&paths.dir)
}
fn checkpoint(point: &str) {
    #[cfg(test)]
    if std::env::var("INGESTER_TEST_CRASH_AT").as_deref() == Ok(point) {
        std::process::exit(86);
    }
    let _ = point;
}
#[cfg(test)]
mod tests;

pub fn update_windows(
    root: &mut Root,
    parent: FeedName,
    diagnostics: &mut impl Write,
) -> io::Result<()> {
    windows::build(root, parent, diagnostics)
}
fn names(path: &Path) -> io::Result<Vec<FeedName>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            return Err(io::Error::other(
                "unexpected non-directory in feed namespace",
            ));
        }
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| io::Error::other("non-UTF8 feed directory"))?;
        names.push(FeedName::new(&name).map_err(io::Error::other)?);
    }
    names.sort();
    Ok(names)
}

/// Reserve generated identities before any parent or derived state changes.
pub fn validate_namespace(catalog: &crate::catalog::Catalog) -> io::Result<()> {
    derived::validate(catalog)?;
    let mut owners = BTreeMap::new();
    for (parent, source) in &catalog.sources {
        for &minutes in &source.history {
            if minutes == 0 || minutes % 1440 != 0 {
                continue;
            }
            let name = format!("{}_{}d", parent.as_str(), minutes / 1440);
            let feed = FeedName::new(&name).map_err(io::Error::other)?;
            if catalog.sources.contains_key(&feed) || catalog.merges.contains_key(&feed) {
                return Err(io::Error::other(
                    "configured feed collides with a generated window",
                ));
            }
            if owners
                .insert(feed, *parent)
                .is_some_and(|old| old != *parent)
            {
                return Err(io::Error::other(
                    "generated windows have conflicting parents",
                ));
            }
        }
    }
    Ok(())
}
