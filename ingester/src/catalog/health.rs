//! Runtime health and publication policy.
use super::{error, CatalogError};
use serde::Deserialize;
use std::{collections::BTreeMap, fs, io, path::Path};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct Thresholds {
    pub healthy_cadence_minutes: u64,
    pub risky_cadence_minutes: u64,
}
impl Thresholds {
    fn valid(self) -> bool {
        self.healthy_cadence_minutes > 0
            && self.healthy_cadence_minutes < self.risky_cadence_minutes
            && self.risky_cadence_minutes <= i64::MAX as u64 / 2
    }
}
#[derive(Debug)]
pub struct Policy {
    pub commit_batch_size: usize,
    pub grace: u64,
    pub archival: u64,
    defaults: Thresholds,
    categories: BTreeMap<String, Thresholds>,
}
impl Default for Policy {
    fn default() -> Self {
        Self {
            commit_batch_size: 1,
            grace: 14400,
            archival: 86400,
            defaults: Thresholds {
                healthy_cadence_minutes: 10080,
                risky_cadence_minutes: 43200,
            },
            categories: BTreeMap::new(),
        }
    }
}
#[derive(Deserialize, Default)]
struct Document {
    #[serde(default)]
    runtime: Runtime,
}
#[derive(Deserialize, Default)]
struct Runtime {
    commit_batch_size: Option<usize>,
    feed_health_single_observation_grace_minutes: Option<u64>,
    feed_health_default_healthy_cadence_minutes: Option<i64>,
    feed_health_default_risky_cadence_minutes: Option<i64>,
    feed_health_archival_threshold_minutes: Option<i64>,
    #[serde(default)]
    feed_health_category_thresholds: BTreeMap<String, Thresholds>,
}
impl Policy {
    pub fn thresholds(&self, category: &str) -> Thresholds {
        self.categories
            .get(category)
            .copied()
            .unwrap_or(self.defaults)
    }
    pub(super) fn load(root: &Path) -> Result<Self, CatalogError> {
        let path = root.join("runtime.yaml");
        let mut policy = Self::default();
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(policy),
            Ok(meta) if meta.is_file() => (),
            _ => return Err(error(&path, "expected regular runtime configuration file")),
        }
        let text = fs::read_to_string(&path)
            .map_err(|_| error(&path, "cannot read runtime configuration"))?;
        let invalid = || error(&path, "invalid runtime YAML or health settings");
        let doc: Document = serde_saphyr::from_str(&text).map_err(|_| invalid())?;
        let r = doc.runtime;
        policy.commit_batch_size = r.commit_batch_size.unwrap_or(1);
        if policy.commit_batch_size == 0 {
            return Err(error(&path, "commit_batch_size must be positive"));
        }
        policy.grace = r
            .feed_health_single_observation_grace_minutes
            .unwrap_or(policy.grace);
        let positive = |value: Option<i64>, fallback: u64| {
            value.filter(|n| *n > 0).map_or(fallback, |n| n as u64)
        };
        policy.archival = positive(r.feed_health_archival_threshold_minutes, policy.archival);
        policy.defaults.healthy_cadence_minutes = positive(
            r.feed_health_default_healthy_cadence_minutes,
            policy.defaults.healthy_cadence_minutes,
        );
        policy.defaults.risky_cadence_minutes = positive(
            r.feed_health_default_risky_cadence_minutes,
            policy.defaults.risky_cadence_minutes,
        );
        policy.categories = r.feed_health_category_thresholds;
        if policy.grace == 0
            || policy.grace > i64::MAX as u64
            || !policy.defaults.valid()
            || policy.categories.values().any(|t| !t.valid())
        {
            return Err(invalid());
        }
        if !policy.categories.is_empty() {
            policy.validate_registry(root)?;
        }
        Ok(policy)
    }
    fn validate_registry(&self, root: &Path) -> Result<(), CatalogError> {
        #[derive(Deserialize)]
        struct Registry {
            #[serde(default)]
            categories: BTreeMap<String, serde::de::IgnoredAny>,
        }
        let path = root.join("categories.yaml");
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Ok(meta) if meta.is_file() => (),
            _ => return Err(error(&path, "expected regular category registry")),
        }
        let text =
            fs::read_to_string(&path).map_err(|_| error(&path, "cannot read category registry"))?;
        let registry: Registry =
            serde_saphyr::from_str(&text).map_err(|_| error(&path, "invalid category registry"))?;
        if !registry.categories.is_empty()
            && self
                .categories
                .keys()
                .any(|key| !registry.categories.contains_key(key))
        {
            return Err(error(
                &root.join("runtime.yaml"),
                "unknown feed health category",
            ));
        }
        Ok(())
    }
}
