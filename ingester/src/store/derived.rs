//! Single-writer merge evaluation after a complete source round.
use super::*;
use crate::{
    catalog::Catalog,
    merge::{Composition, Observation, Status},
    provider,
};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

fn scratch(root: &Root, feed: FeedName) -> PathBuf {
    root.path()
        .join("spool/merges")
        .join(feed.as_str())
        .join("result.v4")
}
pub(super) fn publish(root: &Root, p: &Paths, intent: &Intent, bytes: &[u8]) -> io::Result<()> {
    let path = scratch(root, p.feed);
    let current = sdk::check(ImmutableReader::open(&path))?;
    if sdk::check(current.metadata_json())?
        != Some(serde_json::to_vec(&intent.receipt).map_err(io::Error::other)?)
    {
        return Err(io::Error::other("merge scratch receipt mismatch"));
    }
    let mut ranges = sdk::check(current.named_feed_source_v4(p.feed.as_str()))?;
    files::json(&p.apply.join("parse.json"), &Counts::default())?;
    source::publish(p, intent, bytes, &mut ranges, &std::cell::Cell::new(None))
}
fn fingerprint(value: &impl Serialize) -> io::Result<String> {
    Ok(crate::hash::hex(&Sha256::digest(
        serde_json::to_vec(value).map_err(io::Error::other)?,
    )))
}
fn apply_result(
    root: &Root,
    feed: FeedName,
    receipt: Receipt,
    history: Vec<u64>,
) -> io::Result<()> {
    let p = Paths::new(root, feed)?;
    let intent = Intent {
        derived: true,
        id: Identity {
            feed: feed.as_str().into(),
            hash: receipt.hash.clone(),
            stamp: receipt.stamp,
            policy_version: 1,
        },
        receipt,
        processors: vec![],
        history,
        parent: None,
    };
    files::json(&p.apply.join("intent.json"), &intent)?;
    checkpoint("merge.intent");
    apply_intent(root, &p, &intent, &mut io::sink())?;
    windows::build(root, feed, &mut io::sink())
}
fn next(
    root: &Root,
    feed: FeedName,
    hash: String,
    latest: u32,
    now: u64,
    retry: &mut bool,
) -> io::Result<Option<Receipt>> {
    let mut stamp = latest;
    if let Some(old) = state(root, feed)? {
        if old.receipt.hash == hash {
            return Ok(None);
        }
        if now <= u64::from(old.receipt.stamp) {
            *retry = true;
            return Ok(None);
        }
        stamp = stamp.max(
            old.receipt
                .stamp
                .checked_add(1)
                .ok_or_else(|| io::Error::other("merge clock exhausted"))?,
        );
    }
    if u64::from(stamp) > now {
        *retry = true;
        return Ok(None);
    }
    Ok(Some(Receipt {
        hash,
        stamp,
        fetched_at: now,
        last_modified: None,
    }))
}
fn window_owners(c: &Catalog) -> io::Result<BTreeMap<FeedName, FeedName>> {
    let mut owners = BTreeMap::new();
    for (&feed, windows) in c
        .sources
        .iter()
        .map(|(n, s)| (n, &s.history))
        .chain(c.merges.iter().map(|(n, m)| (n, &m.history)))
    {
        for &m in windows {
            if m == 0 || m % 1440 != 0 || m > u32::MAX as u64 / 60 {
                continue;
            }
            let child = sdk::check(FeedName::new(&format!("{}_{}d", feed.as_str(), m / 1440)))?;
            if c.sources.contains_key(&child) || c.merges.contains_key(&child) {
                return Err(io::Error::other("window collision"));
            }
            owners.insert(child, feed);
        }
    }
    Ok(owners)
}
fn order(c: &Catalog, owners: &BTreeMap<FeedName, FeedName>) -> io::Result<Vec<FeedName>> {
    let mut todo = c.merges.keys().copied().collect::<BTreeSet<_>>();
    let mut ordered = vec![];
    while !todo.is_empty() {
        let before = todo.len();
        for &name in c.merges.keys() {
            if !todo.contains(&name) {
                continue;
            }
            let m = &c.merges[&name];
            if m.sources.is_empty() || m.sources.iter().any(|n| m.exclude.contains(n)) {
                return Err(io::Error::other("invalid merge roles"));
            }
            if c.sources.contains_key(&name)
                || m.ipv.as_deref().is_some_and(|v| v != "ipv4")
                || m.history
                    .iter()
                    .any(|&v| v == 0 || v % 1440 != 0 || v > u32::MAX as u64 / 60)
            {
                return Err(io::Error::other("invalid merge name, family or window"));
            }
            let mut ready = true;
            for n in m.sources.iter().chain(&m.exclude) {
                let parent = sdk::check(FeedName::new(n))?;
                if !owners.contains_key(&parent)
                    && !c.sources.contains_key(&parent)
                    && !c.merges.contains_key(&parent)
                    && n != "anonymous"
                {
                    return Err(io::Error::other(format!("unknown merge input {n}")));
                }
                if todo.contains(owners.get(&parent).unwrap_or(&parent)) {
                    ready = false;
                    break;
                }
            }
            if ready {
                ordered.push(name);
                todo.remove(&name);
            }
        }
        if todo.len() == before {
            return Err(io::Error::other("cyclic merge dependencies"));
        }
    }
    Ok(ordered)
}
pub(super) fn validate(c: &Catalog) -> io::Result<()> {
    if !c.merges.is_empty() {
        order(c, &window_owners(c)?)?;
    }
    Ok(())
}
#[derive(Default, Serialize)]
pub struct Report {
    pub merges: BTreeMap<String, Composition>,
    pub retry: bool,
}
pub fn refresh_merges(
    root: &mut Root,
    c: &Catalog,
    now: u64,
    failures: &BTreeMap<String, u64>,
) -> io::Result<Report> {
    let mut report = Report::default();
    if c.merges.is_empty() {
        return Ok(report);
    }
    let owners = window_owners(c)?;
    let ordered = order(c, &owners)?;
    let anon = sdk::check(FeedName::new("anonymous"))?;
    let synthetic = !c.sources.contains_key(&anon)
        && !c.merges.contains_key(&anon)
        && c.merges
            .values()
            .any(|m| m.sources.iter().chain(&m.exclude).any(|s| s == "anonymous"));
    let available = synthetic && anonymous(root, c, anon, now, &mut report.retry)?;
    let mut disabled = BTreeSet::new();
    for name in ordered {
        let m = &c.merges[&name];
        let mut revisions = BTreeMap::new();
        let composition = Composition::evaluate(name, m, |n| {
            let owner = *owners.get(&n).unwrap_or(&n);
            let enabled = !disabled.contains(&owner)
                && (c.sources.contains_key(&owner)
                    || c.merges.contains_key(&owner)
                    || (synthetic && owner == anon));
            let mut obs = Observation {
                enabled,
                failure_since: failures.get(owner.as_str()).copied(),
                ..Observation::default()
            };
            if enabled && (n != anon || !synthetic || available) {
                if let Some(s) = state(root, n)? {
                    let path = root
                        .path()
                        .join("state/feeds")
                        .join(n.as_str())
                        .join("current.ipv4.v4");
                    obs.usable = ImmutableReader::open(path)
                        .ok()
                        .and_then(|r| r.metadata_json().ok())
                        .and_then(|m| decode_identity(m).ok().flatten())
                        .is_some_and(|id| {
                            id.feed == n.as_str()
                                && id.stamp == s.receipt.stamp
                                && id.hash == s.receipt.hash
                                && id.policy_version == s.policy_version
                        });
                    revisions.insert(
                        n.as_str().to_owned(),
                        (s.receipt.stamp, s.receipt.hash.clone()),
                    );
                    let parent = if owner == n {
                        s
                    } else {
                        state(root, owner)?.unwrap_or(s)
                    };
                    obs.entries = parent.entries;
                    obs.updates = parent.observations;
                    obs.last_change = parent.receipt.stamp.into();
                }
            }
            if report
                .merges
                .get(owner.as_str())
                .is_some_and(|m| m.status == Status::Blocked)
            {
                obs.failure_since = Some(now)
            }
            let mut input = c.merge_input(owner, obs, now);
            if synthetic && owner == anon {
                input.health = crate::merge::Health::Healthy
            }
            Ok(input)
        })?;
        if composition.status == Status::Disabled {
            disabled.insert(name);
        }
        if composition.status == Status::Ready {
            revisions.retain(|n, _| {
                composition.included.contains(n) || composition.subtracted.contains(n)
            });
            let latest = revisions
                .values()
                .map(|r| r.0)
                .max()
                .ok_or_else(|| io::Error::other("empty merge"))?;
            let hash = fingerprint(&(
                &composition.included,
                &composition.subtracted,
                &revisions,
                &m.history,
            ))?;
            if let Some(receipt) = next(root, name, hash, latest, now, &mut report.retry)? {
                composition.materialize(
                    root,
                    &serde_json::to_vec(&receipt).map_err(io::Error::other)?,
                )?;
                apply_result(root, name, receipt, m.history.clone())?;
            }
        }
        report.merges.insert(name.as_str().into(), composition);
    }
    Ok(report)
}

fn anonymous(
    root: &Root,
    c: &Catalog,
    name: FeedName,
    now: u64,
    retry: &mut bool,
) -> io::Result<bool> {
    let mut providers = BTreeMap::new();
    for (&n, s) in &c.sources {
        if !s.roles.iter().any(|r| r == "geoip") {
            continue;
        }
        if let Some(m) = provider::current(root, n)? {
            if m.ipv4 {
                providers.insert(n.as_str().to_owned(), (m.stamp, m.generation));
            }
        }
    }
    let Some(stamp) = providers.values().map(|v| v.0).max() else {
        return Ok(false);
    };
    let Some(receipt) = next(root, name, fingerprint(&providers)?, stamp, now, retry)? else {
        return Ok(true);
    };
    let mut ranges = Vec::new();
    for n in providers.keys() {
        let Some(reader) =
            provider::open(root, sdk::check(FeedName::new(n))?)?.and_then(|r| r.ipv4)
        else {
            return Err(io::Error::other("missing provider"));
        };
        let meta: provider::Metadata = serde_json::from_slice(
            &sdk::check(reader.metadata_json())?
                .ok_or_else(|| io::Error::other("missing GeoIP dictionary"))?,
        )
        .map_err(io::Error::other)?;
        if let Some(i) = meta
            .labels
            .iter()
            .position(|l| matches!(l,provider::Label::Country(code) if code=="ANONYMOUS"))
        {
            let mut source = sdk::check(reader.named_feed_source_v4(&format!("label{i}")))?;
            while let Some(batch) = sdk::check(source.next_batch())? {
                ranges.extend_from_slice(batch)
            }
        }
    }
    struct Geo(Vec<AddressRange<Ipv4Key>>, usize);
    impl RangeSource<AddressRange<Ipv4Key>> for Geo {
        fn next_batch(&mut self) -> iprange_livedb::Result<Option<&[AddressRange<Ipv4Key>]>> {
            let start = self.1;
            self.1 = (start + 1024).min(self.0.len());
            Ok((start != self.1).then_some(&self.0[start..self.1]))
        }
    }
    let dir = files::dir(&root.path().join("spool"), "merges")?;
    let dest = files::dir(&dir, name.as_str())?.join("result.v4");
    sdk::recover_publication(&dest)?;
    let result = sdk::check(create_immutable_feed_v4(
        &dest,
        sdk::tag(b"membership"),
        name,
        Some(&serde_json::to_vec(&receipt).map_err(io::Error::other)?),
        if dest.try_exists()? {
            PublicationPolicy::ReplaceExisting
        } else {
            PublicationPolicy::FailIfExists
        },
        &mut Geo(ranges, 0),
        &sdk::immutable_budget(),
        &sdk::cancellation(),
    ))?;
    if result.publication.publication != PublicationStatus::Published
        || result.cleanup_state() != publication::CleanupState::Clean
    {
        return Err(io::Error::other("anonymous publication needs recovery"));
    }
    apply_result(root, name, receipt, vec![])?;
    Ok(true)
}
