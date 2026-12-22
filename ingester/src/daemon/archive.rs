//! An archived job keeps probing from its last attempt, even across restarts.
use super::{Job, Row, Status};
use crate::{
    catalog::Catalog,
    layout::Root,
    provider,
    store::{self, files},
};
use iprange_livedb::FeedName;
use std::io;

const WEEK: u64 = 7 * 86400;

impl Row {
    pub(in crate::daemon) fn active_failure(&self, now: u64) -> Option<u64> {
        self.failure_since.or(self.undated_failure.then_some(now))
    }
}
impl Job {
    pub(super) fn archive_deadline(
        &mut self,
        root: &Root,
        catalog: &Catalog,
        now: u64,
    ) -> io::Result<bool> {
        let mut transition = None;
        let mut all_archived = true;
        let mut last = None;
        for (key, row) in self.rows() {
            let (Some(start), Some(attempt)) = (row.active_failure(now), row.last_attempt) else {
                all_archived = false;
                continue;
            };
            if !matches!(row.status, Status::Failed | Status::Unavailable) {
                all_archived = false;
                continue;
            }
            let name = FeedName::new(key).expect("catalog name");
            let (stamp, updates) = if self.provider {
                provider::current(root, name)?.map_or((0, 0), |m| (m.stamp, 1))
            } else {
                store::state(root, name)?.map_or((0, 0), |s| (s.receipt.stamp, s.observations))
            };
            let threshold = catalog
                .health
                .stale_minutes(&catalog.sources[&name].category, updates);
            let at = catalog.health.archive_at(threshold, start, stamp.into());
            if at > now {
                transition = Some(transition.map_or(at, |old: u64| old.min(at)));
                all_archived = false;
            }
            last = last.max(Some(attempt));
        }
        self.archive_transition = transition;
        let r = &mut self.record;
        // An active child still needs the ordinary shared transfer. Remember
        // its original deadline across restarts with a changed health policy.
        let prior = r.row.next_due;
        let due = if let Some(attempt) = last.filter(|_| all_archived) {
            r.ordinary_due = r.ordinary_due.or(prior);
            Some(attempt.saturating_add(WEEK))
        } else {
            r.ordinary_due.take().or(prior)
        };
        r.row.next_due = due;
        for child in r.children.values_mut() {
            child.next_due = due;
        }
        Ok(prior != due)
    }

    pub(in crate::daemon) fn refresh_archive(
        &mut self,
        root: &Root,
        catalog: &Catalog,
        now: u64,
    ) -> io::Result<bool> {
        let changed = self.archive_deadline(root, catalog, now)?;
        if changed {
            files::json(&self.path, &self.record)?;
        }
        Ok(changed)
    }
}
