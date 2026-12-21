//! Offline copy-on-write migration from a private, quiescent legacy tree.
use super::*;
use crate::layout::sync_dir;
use sha2::{Digest, Sha256};
use std::io::Read;
use std::os::unix::fs::DirBuilderExt;
use std::time::UNIX_EPOCH;
#[cfg(test)]
mod comparison;
mod ranges;
use ranges::*;
mod publish;
mod report;
pub(super) fn private_json(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let mut out = io::BufWriter::new(File::create_new(path)?);
    serde_json::to_writer(&mut out, value).map_err(io::Error::other)?;
    out.flush()?;
    out.get_ref().sync_all()
}
fn bad() -> io::Error {
    io::Error::other("invalid legacy history data")
}
fn number<T: std::str::FromStr>(s: &str) -> io::Result<T> {
    s.parse().map_err(|_| bad())
}
struct SourceDigest([u8; 32]);

impl Serialize for SourceDigest {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&crate::hash::hex(&self.0))
    }
}

#[derive(Default, Serialize)]
struct Audit {
    source: BTreeMap<String, SourceDigest>,
    ledgers: BTreeMap<String, (usize, usize, String)>,
    raw: BTreeMap<u32, u64>,
    index: Option<BTreeMap<u32, u64>>,
    index_matches: bool,
    resolved: BTreeMap<u32, u64>,
    overlapping: u64,
    estimated: u64,
    latest_only: u64,
    outside_latest: u64,
    ignored_future_cohorts: u64,
    snapshots: usize,
    corrected: usize,
    padded_timestamps: usize,
    raw_available: bool,
    window_difference: Option<u64>,
    generated_window: bool,
    invalid_index: bool,
    observation_from_cohorts: Option<u32>,
    skipped_names: usize,
    newer_snapshots: usize,
    conflicting_snapshots: usize,
}
fn source_key(base: &Path, path: &Path) -> io::Result<String> {
    if !fs::symlink_metadata(path)?.is_file() || !path.canonicalize()?.starts_with(base) {
        return Err(bad());
    }
    relative_key(base, path)
}

fn relative_key(base: &Path, path: &Path) -> io::Result<String> {
    Ok(path
        .strip_prefix(base)
        .map_err(|_| bad())?
        .to_str()
        .ok_or_else(bad)?
        .into())
}

fn read(base: &Path, path: &Path, a: &mut Audit) -> io::Result<Vec<u8>> {
    read_source(path, source_key(base, path)?, a)
}

fn read_source(path: &Path, key: String, a: &mut Audit) -> io::Result<Vec<u8>> {
    let bytes = fs::read(path)?;
    a.source
        .insert(key, SourceDigest(Sha256::digest(&bytes).into()));
    Ok(bytes)
}

// Import destinations are private until the completion marker is durable.
struct PendingFile {
    file: File,
    path: PathBuf,
    length: u64,
    digest: String,
    raw: bool,
}

impl PendingFile {
    fn finish(self) -> io::Result<()> {
        self.file.sync_all()?;
        if ledger::digest(&self.path)? != (self.length, self.digest) {
            return Err(bad());
        }
        if self.raw {
            sync_dir(self.path.parent().ok_or_else(bad)?)?;
        }
        Ok(())
    }
}

type Completion = std::sync::mpsc::SyncSender<PendingFile>;

fn with_completion<T>(prepare: impl FnOnce(&Completion) -> io::Result<T>) -> io::Result<T> {
    // Keep file completion local to this feed. Even an early preparation
    // error must close the channel and join the helper before returning.
    std::thread::scope(|scope| {
        let (pending, files) = std::sync::mpsc::sync_channel::<PendingFile>(4);
        let helper = std::thread::Builder::new().spawn_scoped(scope, move || {
            files.into_iter().try_for_each(PendingFile::finish)
        })?;
        let prepared = prepare(&pending);
        drop(pending);
        helper
            .join()
            .map_err(|_| io::Error::other("import file completion failed"))??;
        prepared
    })
}

fn copy_raw(
    base: &Path,
    raw: &Path,
    cache: &Path,
    a: &mut Audit,
    pending: &Completion,
) -> io::Result<String> {
    let key = source_key(base, raw)?;
    let mut input = File::open(raw)?;
    let mut output = File::create_new(cache)?;
    let mut hash = Sha256::new();
    let mut length = 0u64;
    let mut buf = [0; 65536];
    loop {
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        output.write_all(&buf[..n])?;
        length += n as u64;
        hash.update(&buf[..n]);
    }
    let computed = SourceDigest(hash.finalize().into());
    let digest = crate::hash::hex(&computed.0);
    pending
        .send(PendingFile {
            file: output,
            path: cache.to_owned(),
            length,
            digest: digest.clone(),
            raw: true,
        })
        .map_err(|_| bad())?;
    a.source.insert(key, computed);
    Ok(digest)
}

// A static input permits one containment check per directory. The leaf
// must come directly from read_dir and must itself be a regular file.
struct DatedFile(PathBuf);
impl DatedFile {
    fn decode(
        &self,
        base: &Path,
        a: &mut Audit,
        stamp: u32,
        buf: &mut Vec<u8>,
    ) -> io::Result<(Vec<Span>, u64)> {
        buf.clear();
        File::open(&self.0)?.read_to_end(buf)?;
        a.source.insert(
            relative_key(base, &self.0)?,
            SourceDigest(Sha256::digest(&*buf).into()),
        );
        let decoded = binary(buf, stamp);
        // Keep small reads reusable without retaining a rare large input.
        if buf.capacity() > 65536 {
            *buf = Vec::new();
        }
        decoded
    }
}
fn dated(
    base: &Path,
    dir: &Path,
    snapshot: bool,
    skipped: &mut usize,
) -> io::Result<Vec<(u32, DatedFile)>> {
    let mut files = vec![];
    if dir.try_exists()? {
        if !dir.canonicalize()?.starts_with(base) {
            return Err(bad());
        }
        for item in fs::read_dir(dir)? {
            let item = item?;
            let path = item.path();
            let name = path.file_name().and_then(|n| n.to_str()).ok_or_else(bad)?;
            if snapshot && !name.ends_with(".set") {
                continue;
            }
            let s = name.strip_suffix(".set").unwrap_or(name);
            let kind = item.file_type()?;
            if kind.is_dir() || name.starts_with('.') || (kind.is_symlink() && path.is_dir()) {
                continue;
            }
            let Ok(t) = parse_stamp(s, snapshot) else {
                *skipped += 1;
                continue;
            };
            if !kind.is_file() {
                return Err(bad());
            }
            files.push((t, DatedFile(path)))
        }
    }
    files.sort_unstable_by(|(a, x), (b, y)| a.cmp(b).then_with(|| x.0.cmp(&y.0)));
    Ok(files)
}
fn parse_stamp(s: &str, snapshot: bool) -> io::Result<u32> {
    let t = if snapshot
        && s.len() == 10
        && s.as_bytes()[4] == b'-'
        && s.as_bytes()[7] == b'-'
        && s.is_ascii()
    {
        let year: u32 = number(&s[..4])?;
        let month: usize = number(&s[5..7])?;
        let day: u32 = number(&s[8..])?;
        let mon = [
            "", "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ]
        .get(month)
        .ok_or_else(bad)?;
        ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"]
            .iter()
            .find_map(|w| {
                httpdate::parse_http_date(&format!("{w}, {day:02} {mon} {year} 00:00:00 GMT"))
                    .ok()?
                    .duration_since(UNIX_EPOCH)
                    .ok()?
                    .as_secs()
                    .try_into()
                    .ok()
            })
            .ok_or_else(bad)?
    } else {
        number(s)?
    };
    if t == 0 {
        return Err(bad());
    }
    Ok(t)
}
fn index(base: &Path, lib: &Path, a: &mut Audit) -> io::Result<()> {
    let path = lib.join("retention_cohorts.csv");
    if !path.try_exists()? {
        return Ok(());
    }
    let bytes = read(base, &path, a)?;
    let Ok(rows) = parse_index(&bytes) else {
        a.invalid_index = true;
        return Ok(());
    };
    a.index_matches = rows == a.raw;
    a.index = Some(rows);
    Ok(())
}
fn parse_index(bytes: &[u8]) -> io::Result<BTreeMap<u32, u64>> {
    let mut rows = BTreeMap::<u32, u64>::new();
    for line in std::str::from_utf8(bytes)
        .map_err(|_| bad())?
        .lines()
        .filter(|s| *s != "date_added,ips" && !s.is_empty())
    {
        let (t, n) = line.split_once(',').ok_or_else(bad)?;
        let v = rows.entry(number(t)?).or_default();
        *v = v.checked_add(number(n)?).ok_or_else(bad)?;
    }
    Ok(rows)
}
mod ledgers;
use ledgers::ledgers;

fn replay(
    base: &Path,
    p: &Paths,
    current: &[Span],
    stamp: u32,
    window: u32,
    a: &mut Audit,
) -> io::Result<(Vec<Span>, Vec<Span>)> {
    let lib = base.join("lib").join(p.feed.as_str());
    let mut buf = Vec::with_capacity(4096);
    let mut cohorts = Cohorts::default();
    for (t, path) in dated(base, &lib.join("new"), false, &mut a.skipped_names)? {
        let (group, addresses) = path.decode(base, a, t, &mut buf)?;
        *a.raw.entry(t).or_default() += addresses;
        if t <= stamp {
            cohorts.add_sorted(group)
        } else {
            a.ignored_future_cohorts += addresses
        }
    }
    if a.observation_from_cohorts.is_some() {
        a.index_matches = a.index.as_ref() == Some(&a.raw);
    } else {
        index(base, &lib, a)?;
    }
    let (known, overlap) = cohorts.finish();
    a.overlapping = overlap;
    let exact = coverage_difference(current, &known) == 0;
    if a.observation_from_cohorts.is_some() {
        if !a.index_matches || a.skipped_names != 0 || !exact {
            return Err(io::Error::other(
                "zero observation date lacks verified cohort coverage",
            ));
        }
        crate::log::line(
            &mut io::stderr().lock(),
            format_args!(
                "Warning: {} has a zero observation date, using verified cohort timestamp {stamp}",
                p.feed.as_str()
            ),
        );
    }
    let mut continuous = vec![];
    let mut recent = vec![];
    let cutoff = stamp.saturating_sub(window);
    let snapshots = dated(
        base,
        &base.join("data/history").join(p.feed.as_str()),
        true,
        &mut a.skipped_names,
    )?;
    for (t, path) in snapshots.iter().filter(|(t, _)| *t >= stamp) {
        let (snapshot, _) = path.decode(base, a, stamp, &mut buf)?;
        if *t > stamp {
            a.newer_snapshots += 1;
        }
        if snapshot != current {
            a.conflicting_snapshots += 1;
        }
    }
    let has_prior = snapshots.iter().any(|(t, _)| *t < stamp);
    for (t, path) in snapshots
        .into_iter()
        .filter(|(t, _)| *t < stamp)
        .map(|(t, p)| (t, Some(p)))
        .chain(has_prior.then_some((stamp, None)))
    {
        let mut observed = Vec::new();
        let next = if let Some(ref path) = path {
            observed = path.decode(base, a, t, &mut buf)?.0;
            a.snapshots += 1;
            observed.as_slice()
        } else {
            current
        };
        if t > cutoff {
            let removed = combine(
                &continuous,
                next,
                |x, y, _| if x != 0 && y == 0 { t } else { 0 },
            );
            if !removed.is_empty() {
                recent = combine(&recent, &removed, |x, y, _| x.max(y))
            }
        }
        if exact {
            // Only the preceding membership is needed for removal detection.
            if path.is_some() {
                continuous = observed;
            }
            continue;
        }
        continuous = combine(&continuous, next, |old, new, _| {
            if old != 0 && new != 0 {
                old
            } else {
                new
            }
        });
    }
    // Snapshot replay still supplies removals. When all dates are known,
    // the cohort map itself is the finished first-seen output.
    if exact {
        for &(start, end, date) in &known {
            *a.resolved.entry(date).or_default() += u64::from(end - start) + 1;
        }
        return Ok((known, recent));
    }
    let observed = if has_prior { &continuous[..] } else { current };
    let first = combine(observed, &known, |x, y, n| {
        if x == 0 {
            if y != 0 {
                a.outside_latest += n
            }
            return 0;
        }
        let date = if y != 0 {
            y
        } else {
            a.estimated += n;
            if x == stamp {
                a.latest_only += n
            }
            x
        };
        *a.resolved.entry(date).or_default() += n;
        date
    });
    Ok((first, recent))
}

struct Imported {
    state: FeedState,
    current: Vec<Span>,
    recent: Vec<Span>,
}
fn one(
    root: &Root,
    base: &Path,
    feed: FeedName,
    history: Vec<u64>,
    parent: Option<(String, &Imported)>,
    report: &mut BTreeMap<String, Audit>,
) -> io::Result<Option<Imported>> {
    let name = feed.as_str();
    let lib = base.join("lib").join(name);
    let latest = lib.join("latest");
    let raw = base.join("data").join(format!("{name}.source"));
    if parent.is_none() && !lib.try_exists()? && !raw.try_exists()? {
        return Ok(None);
    }
    let dir = root.path().join("state/feeds").join(name);
    fs::create_dir(&dir)?;
    let p = Paths::at(root, feed, dir);
    let a = report.entry(name.into()).or_default();
    let result = with_completion(|pending| {
        ledgers(base, &lib, &p, a, pending)?;
        let mut hash = None;
        if raw.try_exists()? {
            let dir = root.path().join("spool/cache").join(name);
            fs::create_dir(&dir)?;
            hash = Some(copy_raw(base, &raw, &dir.join("body"), a, pending)?);
            a.raw_available = true;
        }
        if parent.is_none() && !latest.try_exists()? {
            return Ok(None);
        }
        prepare(base, &p, &latest, history, parent, hash, a).map(Some)
    })?;
    sync_dir(&p.dir)?;
    Ok(result)
}

fn prepare(
    base: &Path,
    p: &Paths,
    latest: &Path,
    history: Vec<u64>,
    parent: Option<(String, &Imported)>,
    hash: Option<String>,
    a: &mut Audit,
) -> io::Result<Imported> {
    let name = p.feed.as_str();
    let bytes = latest
        .try_exists()?
        .then(|| read(base, latest, a))
        .transpose()?;
    let mut derived = None;
    let (parent, receipt) = if let Some((parent, r)) = parent {
        {
            let receipt = windows::receipt(&r.state, history[0]);
            let cutoff = receipt.stamp.saturating_sub((history[0] * 60) as u32);
            derived = Some(combine(&r.current, &r.recent, |x, y, _| {
                if x != 0 || y > cutoff {
                    receipt.stamp
                } else {
                    0
                }
            }));
            (Some(parent), receipt)
        }
    } else {
        let fetched_at = latest
            .metadata()?
            .modified()?
            .duration_since(UNIX_EPOCH)
            .map_err(|_| bad())?
            .as_secs();
        let stamp = if fetched_at == 0 {
            index(base, &base.join("lib").join(name), a)?;
            let stamp = a
                .index
                .as_ref()
                .and_then(|index| index.iter().rev().find(|(_, n)| **n != 0))
                .map(|(&t, _)| t)
                .ok_or_else(|| io::Error::other("zero observation date lacks a cohort index"))?;
            a.observation_from_cohorts = Some(stamp);
            stamp
        } else {
            u32::try_from(fetched_at).map_err(|_| bad())?
        };
        (
            None,
            Receipt {
                stamp,
                fetched_at: u64::from(stamp),
                last_modified: None,
                hash: hash.unwrap_or_else(|| {
                    crate::hash::hex(&a.source[&format!("lib/{name}/latest")].0)
                }),
            },
        )
    };
    if receipt.stamp == 0 {
        return Err(bad());
    }
    let current = if let Some(bytes) = bytes {
        let (v, _) = binary(&bytes, receipt.stamp)?;
        if let Some(window) = derived {
            a.window_difference = Some(coverage_difference(&v, &window));
        }
        v
    } else {
        a.generated_window = true;
        derived.ok_or_else(bad)?
    };
    let window = history
        .iter()
        .max()
        .copied()
        .unwrap_or(0)
        .checked_mul(60)
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(bad)?;
    let state = FeedState {
        observations: a
            .ledgers
            .get("history.csv")
            .map_or(1, |r| r.0.max(1) as u64),
        receipt,
        counts: Counts::default(),
        filtered: FilterCounts::default(),
        policy_version: 1,
        entries: current.len() as u64,
        addresses: count(&current),
        added: 0,
        removed: 0,
        history,
        parent,
    };
    let metadata =
        serde_json::to_vec(&Identity::from_state(p.feed, &state)).map_err(io::Error::other)?;
    publish::current(p, &current, &metadata)?;
    let (first, recent) = replay(base, p, &current, state.receipt.stamp, window, a)?;
    // Only parents with pending windows need membership after replay.
    let current = if state.parent.is_none() && !state.history.is_empty() {
        current
    } else {
        drop(current);
        Vec::new()
    };
    publish::history(p, &state, first, &recent, &metadata)?;
    Ok(Imported {
        state,
        current,
        recent,
    })
}
type Report = BTreeMap<String, Audit>;

fn family(
    root: &Root,
    base: &Path,
    feed: FeedName,
    history: &[u64],
    report: &mut Report,
) -> io::Result<usize> {
    let mut total = 0;
    let mut history = history.to_vec();
    history.sort_unstable();
    history.dedup();
    if history
        .iter()
        .any(|m| *m == 0 || m % 1440 != 0 || *m > u32::MAX as u64 / 60)
    {
        return Err(bad());
    }
    let state = one(root, base, feed, history.clone(), None, report)?;
    total += usize::from(state.is_some());
    for minutes in history {
        let child = FeedName::new(&format!("{}_{}d", feed.as_str(), minutes / 1440))
            .map_err(io::Error::other)?;
        let parent = state.as_ref().map(|s| (feed.as_str().to_owned(), s));
        if parent.is_none()
            && base
                .join("lib")
                .join(child.as_str())
                .join("latest")
                .try_exists()?
        {
            return Err(io::Error::other("window has no parent observation"));
        }
        total += usize::from(one(root, base, child, vec![minutes], parent, report)?.is_some());
    }

    Ok(total)
}

// The compressed address count is a poor proxy for decoded range storage.
// Metadata is only a hint. The normal import path validates each source.
fn family_queues(base: &Path, jobs: &[(FeedName, &[u64])]) -> (Vec<usize>, Vec<usize>) {
    const LARGE: u64 = 4 * 1024 * 1024;
    let lib = base.join("lib");
    let size =
        |name: &str| fs::symlink_metadata(lib.join(name).join("latest")).map_or(0, |m| m.len());
    let mut large = Vec::new();
    let mut ordinary = Vec::new();
    for (i, (feed, history)) in jobs.iter().enumerate() {
        let name = feed.as_str();
        let mut bytes = size(name);
        for minutes in *history {
            bytes = bytes.max(size(&format!("{name}_{}d", minutes / 1440)));
        }
        if bytes >= LARGE {
            large.push((std::cmp::Reverse(bytes), i));
        } else {
            ordinary.push(i);
        }
    }
    large.sort_unstable();
    (large.into_iter().map(|(_, i)| i).collect(), ordinary)
}

// Each worker owns disjoint feed directories. Only the caller publishes the union.
fn families(
    root: &Root,
    base: &Path,
    jobs: &[(FeedName, &[u64])],
    spool: &report::Spool,
) -> io::Result<(report::Index, usize)> {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
    let (large, ordinary) = family_queues(base, jobs);
    let next = AtomicUsize::new(0);
    let stopped = AtomicBool::new(false);
    let mut results = std::thread::scope(|scope| {
        let mut workers = Vec::new();
        let count = ordinary.len() + usize::from(!large.is_empty());
        for worker in 0..count.min(4) {
            // One worker drains the large queue before sharing ordinary work.
            let priority = if worker == 0 { large.as_slice() } else { &[] };
            let mut queue = priority.iter().copied().chain(std::iter::from_fn(|| {
                ordinary.get(next.fetch_add(1, Relaxed)).copied()
            }));
            workers.push(std::thread::Builder::new().spawn_scoped(scope, {
                let stopped = &stopped;
                move || {
                    let mut results = Vec::new();
                    while !stopped.load(Relaxed) {
                        let Some(i) = queue.next() else {
                            break;
                        };
                        let (feed, history) = jobs[i];
                        let mut report = Report::new();
                        let result = family(root, base, feed, history, &mut report)
                            .and_then(|n| Ok((n, spool.append(report)?)));
                        let failed = result.is_err();
                        results.push((i, result));
                        if failed {
                            stopped.store(true, Relaxed);
                            break;
                        }
                    }
                    results
                }
            })?);
        }
        let mut results = Vec::new();
        for worker in workers {
            results.extend(
                worker
                    .join()
                    .map_err(|_| io::Error::other("import worker failed"))?,
            );
        }
        Ok::<_, io::Error>(results)
    })?;
    results.sort_unstable_by_key(|r| r.0);
    let mut report = report::Index::new();
    let mut total = 0;
    for (_, result) in results {
        let (n, entries) = result?;
        total += n;
        for (name, entry) in entries {
            if report.insert(name, entry).is_some() {
                return Err(bad());
            }
        }
    }
    Ok((report, total))
}

/// Import only configured names. The source must be a static, private copy.
pub fn import_history(
    catalog: &crate::catalog::Catalog,
    base: &Path,
    dest: &Path,
) -> io::Result<usize> {
    sdk::require_shared_read()?;
    validate_namespace(catalog)?;
    for (name, m) in &catalog.merges {
        for minutes in &m.history {
            let child = FeedName::new(&format!("{}_{}d", name.as_str(), minutes / 1440))
                .map_err(io::Error::other)?;
            if catalog.sources.contains_key(&child) || catalog.merges.contains_key(&child) {
                return Err(bad());
            }
        }
    }
    let base = base.canonicalize()?;
    if !base.join("lib").is_dir()
        || dest
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .canonicalize()?
            .starts_with(&base)
    {
        return Err(bad());
    }
    fs::DirBuilder::new().mode(0o700).create(dest)?;
    let marker = dest.join("import.incomplete");
    let mut guard = File::create_new(&marker)?;
    guard.write_all(b"history import")?;
    guard.sync_all()?;
    drop(guard);
    sync_dir(dest)?;
    sync_dir(dest.canonicalize()?.parent().ok_or_else(bad)?)?;
    let root = Root::open_import(dest)?;
    let state = root.path().join("state");
    let feeds = state.join("feeds");
    let central = state.join("central");
    let spool = root.path().join("spool");
    let cache = spool.join("cache");
    for dir in [&state, &feeds, &central, &cache] {
        fs::create_dir(dir)?;
    }
    let jobs: Vec<_> = catalog
        .sources
        .iter()
        .filter(|(_, s)| !crate::provider::is_provider(s))
        .map(|(f, s)| (*f, s.history.as_slice()))
        .chain(
            catalog
                .merges
                .iter()
                .map(|(f, m)| (*f, m.history.as_slice())),
        )
        .collect();
    let legacy_cache = base.join("data/.cache.json");
    let cache_digest = match fs::symlink_metadata(&legacy_cache) {
        Ok(_) => {
            source_key(&base, &legacy_cache)?;
            Some(ledger::digest(&legacy_cache)?)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            eprintln!("Warning: no data/.cache.json, prior download failures are unknown");
            None
        }
        Err(e) => return Err(e),
    };
    let spool_file = report::Spool::new(&root)?;
    let (mut report, total) = families(&root, &base, &jobs, &spool_file)?;
    if report.is_empty() {
        return Err(io::Error::other("no matching legacy feeds"));
    }
    let audit_file = spool_file.finish(&root, &mut report)?;
    publish::central(&root, &report, total)?;
    report::verify(&base, &audit_file, &report)?;
    drop(audit_file);
    if let Some(expected) = cache_digest {
        let seeded = crate::daemon::seed_failures(
            &root,
            catalog,
            io::BufReader::new(File::open(&legacy_cache)?),
        )?;
        source_key(&base, &legacy_cache)?;
        if ledger::digest(&legacy_cache)? != expected {
            return Err(io::Error::other(
                "legacy failure cache changed during import",
            ));
        }
        eprintln!("Imported failure state for {seeded} sources");
    }
    // Leaf directories were synced by the workers. Persist their parents and
    // the report before making completion visible.
    for dir in [
        &feeds,
        &central,
        &state,
        &cache,
        &spool.join("fetch"),
        &spool.join("inbox"),
        &spool,
        root.path(),
    ] {
        sync_dir(dir)?;
    }
    checkpoint("import.before_complete");
    fs::rename(marker, dest.join("import.complete"))?;
    sync_dir(dest)
        .and_then(|()| root.finish_import())
        .map_err(|error| {
            io::Error::other(format!(
                "import.complete is visible but durable handoff is unconfirmed: {error}"
            ))
        })?;
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn completion_failure_overrides_successful_preparation() {
        let fixture = crate::store::tests::Fixture::new();
        let path = fixture.0.join("history.csv");
        let mut file = File::create_new(&path).unwrap();
        file.write_all(b"100,1,1\n").unwrap();
        let result = with_completion(|pending| {
            pending
                .send(PendingFile {
                    file,
                    path,
                    length: 8,
                    digest: crate::hash::hex(&Sha256::digest(b"100,2,2\n")),
                    raw: false,
                })
                .unwrap();
            Ok(())
        });
        assert!(result.is_err());
    }

    #[test]
    fn large_families_use_largest_window_and_keep_catalog_indices() {
        let fixture = crate::store::tests::Fixture::new();
        let limit = 4 * 1024 * 1024;
        for (name, bytes) in [
            ("small", limit - 1),
            ("parent", 1),
            ("parent_7d", limit + 1),
            ("second", limit),
            ("first", limit),
        ] {
            let path = fixture.0.join("lib").join(name);
            fs::create_dir_all(&path).unwrap();
            File::create_new(path.join("latest"))
                .unwrap()
                .set_len(bytes)
                .unwrap();
        }
        let jobs: [(FeedName, &[u64]); 5] = [
            (FeedName::new("second").unwrap(), &[]),
            (FeedName::new("small").unwrap(), &[]),
            (FeedName::new("first").unwrap(), &[]),
            (FeedName::new("missing").unwrap(), &[]),
            (FeedName::new("parent").unwrap(), &[1440, 10080]),
        ];
        assert_eq!(
            family_queues(&fixture.0, &jobs),
            (vec![4, 0, 2], vec![1, 3])
        );
        assert_eq!(family_queues(&fixture.0, &[]), (vec![], vec![]));
    }

    #[test]
    fn dated_sources_reject_linked_files_and_outside_directories() {
        use std::os::unix::fs::symlink;
        let fixture = crate::store::tests::Fixture::new();
        let base = fixture.0.canonicalize().unwrap();
        let dir = base.join("new");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("1700000000"), "data").unwrap();
        assert_eq!(dated(&base, &dir, false, &mut 0).unwrap().len(), 1);
        symlink("1700000000", dir.join("1700000001")).unwrap();
        assert!(dated(&base, &dir, false, &mut 0).is_err());
        let outside = crate::store::tests::Fixture::new();
        symlink(&outside.0, base.join("history")).unwrap();
        assert!(dated(&base, &base.join("history"), true, &mut 0).is_err());
    }
    #[test]
    fn legacy_import_matches_address_oracle() {
        let mut rows = vec![];
        for i in 1..=89u32 {
            let a = (i * 37) % 95;
            let b = a + (i * 13) % 31;
            rows.push((a, b, i % 11 + 1));
        }
        let mut cohorts = Cohorts::default();
        for group in rows.chunks(7) {
            cohorts.add(group);
            cohorts.flush();
        }
        let (merged, overlaps) = cohorts.finish();
        let mut expected = 0;
        for ip in 0..128 {
            let active = rows
                .iter()
                .filter(|(a, b, _)| *a <= ip && ip <= *b)
                .map(|r| r.2)
                .collect::<Vec<_>>();
            expected += u64::from(active.len() > 1);
            assert_eq!(
                active.iter().min(),
                merged
                    .iter()
                    .find(|(a, b, _)| *a <= ip && ip <= *b)
                    .map(|r| &r.2)
            );
        }
        assert_eq!(overlaps, expected);
        assert_eq!(parse_index(b"10,42\n").unwrap()[&10], 42);
        assert!(parse_index(b"date_added,ips\nbad,42\n").is_err());
        assert_eq!(parse_stamp("1970-01-03", true).unwrap(), 172800);
        assert!(parse_stamp("11527305403", false).is_err());
    }
}
