//! Merge eligibility and set composition over committed v4 inputs.
use crate::{catalog::Merge, layout::Root, store::sdk};
use iprange_livedb::*;
use serde::Serialize;
use std::{collections::BTreeSet, io, path::PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Health {
    Healthy,
    Failing,
    Archived,
    Unmaintained,
}
#[derive(Clone, Copy, Debug)]
pub struct Input {
    pub enabled: bool,
    pub usable: bool,
    pub health: Health,
}
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Warning {
    pub input: String,
    pub health: Health,
    pub message: &'static str,
}
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Disabled,
    Blocked,
    Ready,
}
#[derive(Debug, Serialize)]
pub struct Composition {
    pub name: String,
    pub status: Status,
    pub included: Vec<String>,
    pub subtracted: Vec<String>,
    pub blocked: Vec<String>,
    pub warnings: Vec<Warning>,
}
impl Composition {
    /// Evaluate additive eligibility first. A disabled merge needs no exclusion checks.
    pub fn evaluate(
        name: FeedName,
        config: &Merge,
        mut lookup: impl FnMut(FeedName) -> io::Result<Input>,
    ) -> io::Result<Self> {
        let mut out = Self {
            name: name.as_str().into(),
            status: Status::Disabled,
            included: vec![],
            subtracted: vec![],
            blocked: vec![],
            warnings: vec![],
        };
        let additions = config.sources.iter().collect::<BTreeSet<_>>();
        let exclusions = config.exclude.iter().collect::<BTreeSet<_>>();
        if !additions.is_disjoint(&exclusions) {
            return Err(io::Error::other("merge input has both roles"));
        }
        for n in additions {
            let input = lookup(sdk::check(FeedName::new(n))?)?;
            if !input.enabled || matches!(input.health, Health::Archived | Health::Unmaintained) {
                continue;
            }
            if input.usable {
                out.included.push(n.clone())
            } else {
                out.blocked.push(n.clone())
            }
        }
        if out.included.is_empty() && out.blocked.is_empty() {
            return Ok(out);
        }
        for n in exclusions {
            let input = lookup(sdk::check(FeedName::new(n))?)?;
            if !input.enabled || !input.usable {
                out.blocked.push(n.clone());
                continue;
            }
            out.subtracted.push(n.clone());
            if input.health != Health::Healthy {
                out.warnings.push(Warning {
                    input: n.clone(),
                    health: input.health,
                    message: "Using the last committed exclusion list",
                });
            }
        }
        out.status = if out.blocked.is_empty() {
            Status::Ready
        } else {
            Status::Blocked
        };
        Ok(out)
    }
    /// Materialize into private work space before the standard output filter.
    pub(crate) fn materialize(&self, root: &mut Root, metadata: &[u8]) -> io::Result<PathBuf> {
        if self.status != Status::Ready || self.included.is_empty() {
            return Err(io::Error::other("merge is not ready"));
        }
        let names = |items: &[String]| {
            items
                .iter()
                .map(|n| sdk::check(FeedName::new(n)))
                .collect::<io::Result<Vec<_>>>()
        };
        let included = names(&self.included)?;
        let excluded = names(&self.subtracted)?;
        let feed = sdk::check(FeedName::new(&self.name))?;
        let cancel = sdk::cancellation();
        let readers = included
            .iter()
            .chain(&excluded)
            .map(|name| {
                sdk::check(ImmutableReader::open(
                    root.path().join("data/feeds").join(name.as_str()).join(
                        crate::store::state(root, *name)?
                            .ok_or_else(|| io::Error::other("missing merge input"))?
                            .current_file(),
                    ),
                ))
            })
            .collect::<io::Result<Vec<_>>>()?;
        let scopes = readers
            .iter()
            .map(|r| {
                sdk::check(sdk::check(r.membership_query())?.all_feeds(
                    MembershipQueryBudget {
                        max_heap_bytes: 8 * 1024 * 1024,
                    },
                    &cancel,
                ))
            })
            .collect::<io::Result<Vec<_>>>()?;
        let refs = scopes.iter().collect::<Vec<_>>();
        let algebra = sdk::check(MembershipAlgebra::new(
            &refs,
            MembershipAlgebraBudget {
                max_heap_bytes: 48 * 1024 * 1024,
                max_sources: sdk::check(refs.len().try_into())?,
            },
            &cancel,
        ))?;
        let operation = if excluded.is_empty() {
            AlgebraSetOperation::Union(FeedSelection::Named(&included))
        } else {
            AlgebraSetOperation::Exclusion {
                included: FeedSelection::Named(&included),
                excluded: FeedSelection::Named(&excluded),
            }
        };
        let work = crate::layout::directory(&root.path().join("spool"), "merges")?;
        let destination = crate::layout::directory(&work, feed.as_str())?.join("result.v4");
        sdk::recover_publication(&destination)?;
        let result = sdk::check(algebra.publish_set(
            &destination,
            sdk::tag(b"membership"),
            operation,
            AlgebraOutputMode::Flat(feed),
            Some(metadata),
            if destination.try_exists()? {
                PublicationPolicy::ReplaceExisting
            } else {
                PublicationPolicy::FailIfExists
            },
            AlgebraOutputBudget {
                max_output_pages: 262144,
                max_open_files: 4,
            },
            &cancel,
        ))?;
        if result.publication.publication != PublicationStatus::Published
            || result.cleanup_state() != publication::CleanupState::Clean
        {
            return Err(io::Error::other("merge publication requires recovery"));
        }
        Ok(destination)
    }
}

/// Live observations change independently of the startup policy.
#[derive(Clone, Copy, Debug, Default)]
pub struct Observation {
    pub last_change: u64,
    pub updates: u64,
    pub failure_since: Option<u64>,
    pub entries: u64,
    pub enabled: bool,
    pub usable: bool,
}
impl crate::catalog::Catalog {
    pub fn merge_input(&self, name: FeedName, observation: Observation, now: u64) -> Input {
        let (category, roles, exempt) = if let Some(source) = self.sources.get(&name) {
            (
                source.category.as_str(),
                source.roles.as_slice(),
                source.exclude_from_unmaintained,
            )
        } else if let Some(merge) = self.merges.get(&name) {
            (
                merge.category.as_str(),
                merge.roles.as_slice(),
                merge.exclude_from_unmaintained,
            )
        } else {
            ("", &[][..], false)
        };
        let exempt = exempt
            || roles.iter().any(|r| {
                matches!(
                    r.as_str(),
                    "critical_infrastructure" | "provider_context" | "asn" | "geoip"
                )
            });
        let age = |stamp| now.saturating_sub(stamp) / 60;
        let gap = if observation.last_change == 0 {
            0
        } else {
            age(observation.last_change)
        };
        let threshold = self.health.stale_minutes(category, observation.updates);
        let health = if let Some(start) = observation.failure_since {
            if now
                >= self
                    .health
                    .archive_at(threshold, start, observation.last_change)
            {
                Health::Archived
            } else {
                Health::Failing
            }
        } else if !exempt && observation.entries > 0 && gap >= threshold {
            Health::Unmaintained
        } else {
            Health::Healthy
        };
        Input {
            enabled: observation.enabled,
            usable: observation.usable,
            health,
        }
    }
}

impl crate::catalog::health::Policy {
    pub(crate) fn stale_minutes(&self, category: &str, updates: u64) -> u64 {
        let stale = 2 * self.thresholds(category).risky_cadence_minutes;
        if updates <= 1 {
            stale.max(self.grace)
        } else {
            stale
        }
    }
    pub(crate) fn archive_at(&self, threshold: u64, start: u64, last_change: u64) -> u64 {
        let since = if last_change == 0 {
            start
        } else {
            start.min(last_change)
        };
        since.saturating_add(threshold.saturating_add(self.archival).saturating_mul(60))
    }
}
