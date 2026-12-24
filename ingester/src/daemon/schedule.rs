//! Durable attempts are separate from membership stamps and HTTP validators.
#[path = "archive.rs"]
mod archive;
#[path = "schedule_legacy.rs"]
mod legacy;
use super::diagnostics::{micros, Failure, Timings};
use crate::{
    acquire::Session,
    catalog::Catalog,
    hash,
    layout::Root,
    provider,
    store::{self, files},
};
use iprange_livedb::FeedName;
pub(crate) use legacy::seed_failures;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, io, path::PathBuf};

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub(super) enum Status {
    #[default]
    Pending,
    Running,
    Applied,
    Unchanged,
    Failed,
    Unavailable,
    ClockDeferred,
}
#[derive(Serialize, Deserialize, Default, Debug, Clone)]
pub(super) struct Row {
    pub status: Status,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<Failure>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timings: Option<Timings>,
    #[serde(default)]
    pub failure_since: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub undated_failure: bool,
    failures: u32,
    last_attempt: Option<u64>,
    last_success: Option<u64>,
    pub next_due: Option<u64>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    schema: u8,
    name: String,
    identity: String,
    selected: Vec<Option<u32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ordinary_due: Option<u64>,
    row: Row,
    children: BTreeMap<String, Row>,
}
pub(super) struct Job {
    pub name: FeedName,
    pub children: Vec<FeedName>,
    pub provider: bool,
    frequency: u64,
    path: PathBuf,
    record: Record,
    pub archive_transition: Option<u64>,
}
fn deadline(base: u64, frequency: u64, failures: u32) -> Option<u64> {
    let minutes = if failures > 0 {
        let f = frequency.max(1);
        f.div_ceil(16)
            .saturating_mul(1u64 << (failures - 1).min(16))
            .min(f)
            .min(43200)
    } else if frequency == 0 {
        return None;
    } else {
        let margin = if frequency <= 30 {
            0
        } else {
            (frequency.saturating_add(50) / 100).min(10)
        };
        frequency.saturating_add(margin)
    };
    Some(base.saturating_add(minutes.saturating_mul(60)))
}
#[derive(Clone, Copy, Debug)]
pub(super) enum ResultKind {
    Applied,
    Unchanged,
    Failed,
    Rejected,
    Unavailable,
    Deferred(u32),
}
impl ResultKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Applied => "applied",
            Self::Unchanged => "unchanged",
            Self::Failed => "failed",
            Self::Rejected => "input_rejected",
            Self::Unavailable => "unavailable",
            Self::Deferred(_) => "clock_deferred",
        }
    }
}
impl Row {
    fn begin(&mut self, time: u64) {
        self.error = None;
        self.timings = Some(Timings {
            start: Some(std::time::Instant::now()),
            ..Timings::default()
        });
        self.last_attempt = Some(time);
        self.status = Status::Running;
    }
    fn finish(&mut self, outcome: ResultKind, frequency: u64, time: u64) {
        use ResultKind::*;
        if let Some(t) = &mut self.timings {
            t.attempt_us = t.start.take().map(micros);
        }
        self.error = match outcome {
            Applied | Unchanged => None,
            Deferred(previous_stamp) => Some(Failure::ClockDeferred { previous_stamp }),
            Rejected => self.error.or(Some(Failure::InputRejected)),
            Failed => self.error.or(Some(Failure::InvalidSource)),
            Unavailable => self.error,
        };
        self.status = match outcome {
            Applied | Unchanged => {
                self.failure_since = None;
                self.undated_failure = false;
                self.failures = 0;
                self.last_success = Some(time);
                if matches!(outcome, Applied) {
                    Status::Applied
                } else {
                    Status::Unchanged
                }
            }
            Failed | Rejected | Unavailable => {
                self.failure_since.get_or_insert(time);
                self.undated_failure = false;
                self.failures = self.failures.saturating_add(1);
                if matches!(outcome, Failed | Rejected) {
                    Status::Failed
                } else {
                    Status::Unavailable
                }
            }
            Deferred(stamp) => {
                self.next_due = Some(u64::from(stamp) + 1);
                self.status = Status::ClockDeferred;
                return;
            }
        };
        self.next_due = deadline(time, frequency, self.failures);
    }
}
impl Job {
    pub(super) fn row_mut(&mut self, name: FeedName) -> &mut Row {
        self.record
            .children
            .get_mut(name.as_str())
            .unwrap_or(&mut self.record.row)
    }
    pub fn parent_timing(&self) -> Option<&Timings> {
        self.record.row.timings.as_ref()
    }
    pub fn due(&self) -> Option<u64> {
        self.record.row.next_due
    }
    pub fn rows(&self) -> impl Iterator<Item = (&str, &Row)> {
        let r = &self.record;
        self.children
            .is_empty()
            .then_some((self.name.as_str(), &r.row))
            .into_iter()
            .chain(r.children.iter().map(|(k, v)| (k.as_str(), v)))
    }
    fn selected(&self, root: &Root) -> io::Result<Vec<Option<u32>>> {
        if self.provider {
            return Ok(vec![provider::current(root, self.name)?.map(|m| m.stamp)]);
        }
        let names = if self.children.is_empty() {
            std::slice::from_ref(&self.name)
        } else {
            &self.children
        };
        names
            .iter()
            .map(|&name| Ok(store::state(root, name)?.map(|s| s.receipt.stamp)))
            .collect()
    }
    fn matches_source(&self, root: &Root, catalog: &Catalog) -> io::Result<bool> {
        let source = &catalog.sources[&self.name];
        if self.provider {
            let Some(m) = provider::current(root, self.name)? else {
                return Ok(false);
            };
            provider::matches_source(&m, source)
        } else {
            let Some(state) = store::state(root, self.name)? else {
                return Ok(false);
            };
            crate::fetch::matches_source(root, self.name, source, &state.receipt)
        }
    }
    pub fn begin(&mut self, root: &Root, time: u64) -> io::Result<()> {
        self.record.selected = self.selected(root)?;
        self.record.ordinary_due = None;
        self.record.row.begin(time);
        for row in self.record.children.values_mut() {
            row.begin(time);
        }
        files::json(&self.path, &self.record)
    }
    pub fn finish(
        &mut self,
        root: &Root,
        catalog: &Catalog,
        results: &[(FeedName, ResultKind)],
        time: u64,
    ) -> io::Result<()> {
        use ResultKind::*;
        let mut overall = Unchanged;
        for &(name, result) in results {
            if let Some(row) = self.record.children.get_mut(name.as_str()) {
                row.finish(result, self.frequency, time);
            }
            overall = match (overall, result) {
                (Deferred(a), Deferred(b)) => Deferred(a.max(b)),
                (Deferred(s), _) | (_, Deferred(s)) => Deferred(s),
                (Failed, _) | (_, Failed | Rejected) => Failed,
                (Unavailable, _) | (_, Unavailable) => Unavailable,
                (Applied, _) | (_, Applied) => Applied,
                _ => Unchanged,
            };
        }
        self.record.selected = self.selected(root)?;
        self.record.ordinary_due = None;
        let outcome = if self.children.is_empty() {
            results
                .first()
                .ok_or_else(|| io::Error::other("missing attempt result"))?
                .1
        } else {
            overall
        };
        self.record.row.finish(outcome, self.frequency, time);
        self.archive_deadline(root, catalog, time)?;
        for row in self.record.children.values_mut() {
            row.next_due = self.record.row.next_due;
        }
        files::json(&self.path, &self.record)
    }
    fn restore(
        &mut self,
        root: &Root,
        catalog: &Catalog,
        now: u64,
        rejected: Option<Failure>,
        recovered: &mut impl FnMut(FeedName, ResultKind),
    ) -> io::Result<()> {
        if !self.path.try_exists()? {
            return Ok(());
        }
        let old: Record = files::read_json(&self.path)?;
        if old.schema != 1 || old.name != self.record.name {
            return Err(io::Error::other("invalid schedule record"));
        }
        if old.identity != self.record.identity {
            return Ok(());
        }
        if old.children.keys().ne(self.record.children.keys()) {
            return Err(io::Error::other("invalid schedule membership"));
        }
        let current = self.selected(root)?;
        if old.row.status != Status::Running && old.selected != current {
            // A one-shot command may have changed a static source while stopped.
            return Ok(());
        }
        self.record = old;
        if self.record.row.status == Status::Running {
            self.record.row.timings = None;
            self.record.row.error = None;
            for child in self.record.children.values_mut() {
                child.timings = None;
                child.error = None;
            }
            if rejected.is_some()
                && self.children.is_empty()
                && !self.provider
                && current == self.record.selected
            {
                self.record.row.error = rejected;
                self.finish(root, catalog, &[(self.name, ResultKind::Rejected)], now)?;
                recovered(self.name, ResultKind::Rejected);
                return Ok(());
            }
            // Recovery may have committed the inbox before this attempt was settled.
            if self.children.is_empty()
                && current > self.record.selected
                && self.matches_source(root, catalog)?
            {
                let time = self.record.row.last_attempt.unwrap_or(now).min(now);
                self.finish(root, catalog, &[(self.name, ResultKind::Applied)], time)?;
                recovered(self.name, ResultKind::Applied);
            } else {
                self.record.row.next_due = Some(now);
                self.record.row.status = Status::Pending;
                for child in self.record.children.values_mut() {
                    child.status = Status::Pending;
                    child.next_due = Some(now);
                }
            }
        }
        Ok(())
    }
}
pub(super) fn load(root: &Root, catalog: &Catalog, now: u64) -> io::Result<Vec<Job>> {
    load_recovered(root, catalog, now, &BTreeMap::new(), |_, _| {})
}
pub(super) fn load_recovered(
    root: &Root,
    catalog: &Catalog,
    now: u64,
    rejected: &BTreeMap<FeedName, Failure>,
    mut recovered: impl FnMut(FeedName, ResultKind),
) -> io::Result<Vec<Job>> {
    let base = files::dir(root.path(), "data")?;
    let feeds = files::dir(&base, "feeds")?;
    let providers = files::dir(&base, "providers")?;
    let artifacts = files::dir(&base, "artifacts")?;
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    for (&name, source) in &catalog.sources {
        if source.frequency.is_none() {
            return Err(io::Error::other("missing source frequency"));
        }
        if let Some(parent) = Session::parent(source)? {
            groups.entry((parent, true)).or_default().push(name);
        } else {
            groups.entry((name, false)).or_default();
        }
    }
    let mut jobs = Vec::new();
    for ((name, artifact), children) in groups {
        let (frequency, encoded, dir, is_provider) = if artifact {
            let parent = catalog
                .artifacts
                .get(&name)
                .ok_or_else(|| io::Error::other("missing artifact"))?;
            let sources: Vec<_> = children
                .iter()
                .map(|f| (f.as_str(), &catalog.sources[f]))
                .collect();
            (
                parent.frequency,
                serde_json::to_vec(&(parent, sources)),
                &artifacts,
                false,
            )
        } else {
            let source = &catalog.sources[&name];
            (
                source.frequency.unwrap(),
                serde_json::to_vec(source),
                &feeds,
                provider::is_provider(source),
            )
        };
        if frequency > u64::from(u32::MAX) / 60 {
            return Err(io::Error::other("invalid schedule frequency"));
        }
        let identity = hash::hex(&Sha256::digest(encoded.map_err(io::Error::other)?));
        let row = Row {
            next_due: Some(now),
            ..Row::default()
        };
        let record = Record {
            schema: 1,
            name: name.as_str().into(),
            identity,
            selected: Vec::new(),
            ordinary_due: None,
            children: children
                .iter()
                .map(|f| (f.as_str().to_owned(), row.clone()))
                .collect(),
            row,
        };
        let mut job = Job {
            name,
            children,
            provider: is_provider,
            frequency,
            path: files::dir(if is_provider { &providers } else { dir }, name.as_str())?
                .join("schedule.json"),
            record,
            archive_transition: None,
        };
        job.restore(
            root,
            catalog,
            now,
            rejected.get(&name).copied(),
            &mut recovered,
        )?;
        job.refresh_archive(root, catalog, now)?;
        jobs.push(job);
    }
    Ok(jobs)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn go_deadlines_and_retries() {
        for (freq, failures, minutes) in [
            (120, 0, 121),
            (30, 0, 30),
            (60, 3, 16),
            (60, 12, 60),
            (60, 1, 4),
            (1, 100, 1),
            (2000, 0, 2010),
            (0, 1, 1),
            (100000, u32::MAX, 43200),
        ] {
            assert_eq!(deadline(123, freq, failures), Some(123 + 60 * minutes));
        }
        assert_eq!(deadline(1, 0, 0), None);
        assert_eq!(deadline(u64::MAX, 1, 0), Some(u64::MAX));
    }
    #[test]
    fn deferral_preserves_failures_until_verified_success() {
        let mut row = Row::default();
        row.finish(ResultKind::Unavailable, 60, 10);
        row.finish(ResultKind::Deferred(500), 60, 20);
        assert_eq!(
            (row.next_due, row.failures, row.last_success),
            (Some(501), 1, None)
        );
        row.finish(ResultKind::Unchanged, 60, 501);
        assert_eq!(
            (row.next_due, row.failures, row.last_success),
            (Some(4161), 0, Some(501))
        );
    }

    #[test]
    fn shipped_catalog_has_one_deadline_per_parent_and_covers_all_sources() {
        let mut catalog = crate::catalog::load(std::path::Path::new("../configs/firehol")).unwrap();
        let dir = std::env::temp_dir().join(format!("schedule-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let root = Root::open(&dir).unwrap();
        let mut jobs = load(&root, &catalog, 123).unwrap();
        assert_eq!(
            jobs.iter().flat_map(Job::rows).count(),
            catalog.sources.len()
        );
        assert!(jobs.iter().all(|job| job.due() == Some(123)));
        let parent = jobs
            .iter_mut()
            .find(|job| job.name.as_str() == "dronebl" && !job.children.is_empty())
            .unwrap();
        assert_eq!(parent.children.len(), 13);
        parent.begin(&root, 123).unwrap();
        let failed: Vec<_> = parent
            .children
            .iter()
            .map(|&name| (name, ResultKind::Unavailable))
            .collect();
        parent.finish(&root, &catalog, &failed, 123).unwrap();
        for clock in [362, 363, 364] {
            let restored = load(&root, &catalog, clock).unwrap();
            let job = restored
                .iter()
                .find(|job| !job.children.is_empty())
                .unwrap();
            assert_eq!(job.due(), Some(363));
            assert!(job
                .rows()
                .all(|(_, r)| r.failures == 1 && r.next_due == job.due()));
        }
        let at = parent.archive_transition.unwrap();
        assert!(!parent.refresh_archive(&root, &catalog, at - 1).unwrap());
        assert_eq!(parent.due(), Some(363));
        let time = 365 * 86400;
        assert!(parent.refresh_archive(&root, &catalog, time).unwrap());
        assert_eq!(parent.due(), Some(123 + 604800));
        assert_eq!(parent.archive_transition, None);
        let archival = catalog.health.archival;
        catalog.health.archival = 2 * 365 * 1440;
        let restored = load(&root, &catalog, time).unwrap();
        assert_eq!(
            restored
                .iter()
                .find(|job| job.name == parent.name)
                .unwrap()
                .due(),
            Some(363)
        );
        catalog.health.archival = archival;
        parent.begin(&root, time).unwrap();
        parent.finish(&root, &catalog, &failed, time).unwrap();
        assert_eq!(parent.due(), Some(time + 604800));
        let mut mixed = failed;
        mixed[0].1 = ResultKind::Unchanged;
        parent.begin(&root, time + 604800).unwrap();
        parent
            .finish(&root, &catalog, &mixed, time + 604800)
            .unwrap();
        assert_eq!(parent.due(), deadline(time + 604800, parent.frequency, 3));
        mixed[0].1 = ResultKind::Deferred(time as u32 + 604810);
        parent.begin(&root, time + 604805).unwrap();
        parent
            .finish(&root, &catalog, &mixed, time + 604805)
            .unwrap();
        assert_eq!(parent.due(), Some(time + 604811));
        drop(root);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
