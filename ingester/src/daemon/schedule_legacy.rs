//! One-time translation of the Go cache into ordinary scheduler records.
use super::*;
use std::io::Read;

#[derive(Deserialize)]
struct Cache {
    entries: BTreeMap<String, Failure>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Failure {
    download_failures: u32,
    failure_started_date: i64,
    checked_date: i64,
    last_status: String,
}

fn positive(value: i64) -> Option<u64> {
    u64::try_from(value).ok().filter(|&v| v != 0)
}

impl Failure {
    fn seed(&self, row: &mut Row) -> bool {
        if self.download_failures == 0
            && !matches!(
                self.last_status.as_str(),
                "download_failed" | "missing_env" | "url_resolve_failed" | "unavailable"
            )
        {
            return false;
        }
        row.failures = self.download_failures;
        row.last_attempt = positive(self.checked_date);
        row.failure_since = positive(self.failure_started_date).or(row.last_attempt);
        row.undated_failure = row.failure_since.is_none();
        row.status = Status::Unavailable;
        true
    }
}

pub(crate) fn seed_failures(
    root: &Root,
    catalog: &Catalog,
    reader: impl Read,
) -> io::Result<usize> {
    let cache: Cache = serde_json::from_reader(reader)
        .map_err(|_| io::Error::other("invalid legacy failure cache"))?;
    let mut count = 0;
    let now = super::super::now()?;
    for mut job in load(root, catalog, now)? {
        let mut changed = false;
        if job.children.is_empty() {
            if let Some(item) = cache.entries.get(job.name.as_str()) {
                changed = item.seed(&mut job.record.row);
                count += usize::from(changed);
            }
        } else {
            for (name, row) in &mut job.record.children {
                if cache.entries.get(name).is_some_and(|item| item.seed(row)) {
                    count += 1;
                    changed = true;
                }
            }
        }
        if changed {
            job.record.selected = job.selected(root)?;
            job.archive_deadline(root, catalog, now)?;
            files::json(&job.path, &job.record)?;
        }
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn legacy_status_and_date_fallbacks() {
        let mut row = Row::default();
        assert!(!Failure::default().seed(&mut row));
        let mut prior = Failure {
            last_status: "download_failed".into(),
            checked_date: 100,
            ..Default::default()
        };
        assert!(prior.seed(&mut row));
        assert_eq!(row.failure_since, Some(100));
        prior.checked_date = -1;
        assert!(prior.seed(&mut row));
        assert_eq!(row.failure_since, None);
    }

    #[test]
    fn imported_streak_survives_restart_until_success() {
        let catalog = crate::catalog::load(std::path::Path::new("../configs/firehol")).unwrap();
        let dir = std::env::temp_dir().join(format!("legacy-schedule-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let root = Root::open(&dir).unwrap();
        let data = br#"{"entries":{
            "sblam":{"download_failures":66,"checked_date":100,"failure_started_date":50,"last_status":"updated"},
            "dronebl_bottler":{"download_failures":2,"checked_date":90},
            "dshield":{"download_failures":1},
            "absent":{"download_failures":12}
        }}"#;
        assert_eq!(seed_failures(&root, &catalog, &data[..]).unwrap(), 3);
        let time = crate::daemon::now().unwrap();
        let jobs = load(&root, &catalog, time).unwrap();
        let active = crate::daemon::active_failures(&jobs, time);
        assert_eq!(active["dronebl_bottler"], 90);
        assert_eq!(active["sblam"], 50);
        assert_eq!(active["dshield"], time);
        let source = FeedName::new("dshield").unwrap();
        let observation = crate::merge::Observation {
            last_change: time - 31 * 86400,
            updates: 3,
            entries: 1,
            failure_since: Some(active["dshield"]),
            ..Default::default()
        };
        assert_eq!(
            catalog.merge_input(source, observation, time).health,
            crate::merge::Health::Failing
        );
        let mut job = jobs
            .into_iter()
            .find(|j| j.name.as_str() == "sblam")
            .unwrap();
        assert_eq!(job.due(), Some(100 + 604800));
        assert_eq!(job.record.row.failures, 66);
        job.begin(&root, time).unwrap();
        job.finish(&root, &catalog, &[(job.name, ResultKind::Failed)], time)
            .unwrap();
        assert_eq!(job.record.row.failures, 67);
        for week in 1..=3 {
            let due = time + week * 604800;
            job = load(&root, &catalog, due - 1)
                .unwrap()
                .into_iter()
                .find(|j| j.name == job.name)
                .unwrap();
            assert_eq!(job.due(), Some(due));
            job.begin(&root, due).unwrap();
            job.finish(
                &root,
                &catalog,
                &[(job.name, ResultKind::Unavailable)],
                due + 1,
            )
            .unwrap();
        }
        let time = time + 4 * 604800;
        job.begin(&root, time).unwrap();
        assert_eq!(job.record.row.failure_since, Some(50));
        job.finish(
            &root,
            &catalog,
            &[(job.name, ResultKind::Deferred(200))],
            time,
        )
        .unwrap();
        assert_eq!(job.record.row.failure_since, Some(50));
        job.finish(&root, &catalog, &[(job.name, ResultKind::Unchanged)], time)
            .unwrap();
        assert_eq!(job.due(), deadline(time, job.frequency, 0));
        let restored = load(&root, &catalog, time).unwrap();
        assert!(!crate::daemon::active_failures(&restored, time).contains_key("sblam"));
        assert_eq!(
            restored
                .iter()
                .find(|j| j.name == job.name)
                .unwrap()
                .record
                .row
                .failures,
            0
        );
        drop(root);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
