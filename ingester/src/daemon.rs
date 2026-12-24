//! Single-writer daemon. Only independent ordinary downloads share the root.
mod diagnostics;
mod dispatch;
mod monitor;
mod schedule;
mod telemetry;
pub(crate) use schedule::seed_failures;

use crate::{
    catalog::Catalog,
    layout::Root,
    store::{self, files},
};
use monitor::Monitor;
pub use monitor::StatusServer;
use schedule::{Job, Row, Status};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    io,
    net::SocketAddr,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering::Relaxed},
        Arc, Mutex,
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

fn now() -> io::Result<u64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_secs())
}

#[derive(Serialize, Default)]
struct Snapshot {
    phase: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_known_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    failure: Option<&'static str>,
    updated_at: u64,
    progress_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    address: Option<SocketAddr>,
    active: Vec<String>,
    feeds: BTreeMap<String, Row>,
    merges: BTreeMap<String, crate::merge::Composition>,
    dropped_logs: u64,
    metrics: telemetry::Metrics,
    oldest_due: Option<u64>,
    overdue_seconds: u64,
}
#[derive(serde::Deserialize)]
struct Earlier {
    updated_at: u64,
    last_known_at: Option<u64>,
    feeds: BTreeMap<String, Row>,
}
impl Snapshot {
    fn recovering(path: &Path, time: u64) -> Self {
        let mut next = Self {
            phase: "recovering",
            progress_at: time,
            ..Self::default()
        };
        // Monitoring history is advisory. Malformed status cannot block recovery.
        if let Some(old) = std::fs::symlink_metadata(path)
            .ok()
            .filter(|m| m.is_file())
            .and_then(|_| std::fs::File::open(path).ok())
            .and_then(|file| serde_json::from_reader::<_, Earlier>(io::BufReader::new(file)).ok())
        {
            if !old.feeds.is_empty() {
                next.last_known_at = Some(old.last_known_at.unwrap_or(old.updated_at));
                next.feeds = old.feeds;
            }
        }
        next
    }
    fn write(&mut self, path: &Path) -> io::Result<()> {
        self.updated_at = now()?;
        self.oldest_due = self.feeds.values().filter_map(|row| row.next_due).min();
        self.overdue_seconds = self
            .updated_at
            .saturating_sub(self.oldest_due.unwrap_or(self.updated_at));
        files::json(path, self)
    }
}
struct Reporter<'a> {
    path: &'a Path,
    snapshot: Mutex<Snapshot>,
    monitor: Monitor,
    stop: &'a AtomicBool,
    done: AtomicBool,
}
impl Reporter<'_> {
    fn report(&self, phase: &'static str, jobs: &[Job]) -> io::Result<()> {
        let mut s = self
            .snapshot
            .lock()
            .map_err(|_| io::Error::other("status unavailable"))?;
        s.phase = if phase == "running" && self.stop.load(Relaxed) {
            "stopping"
        } else {
            phase
        };
        s.dropped_logs = self.monitor.dropped();
        s.metrics = self.monitor.telemetry.snapshot();
        s.progress_at = now()?;
        if phase == "running" && s.last_known_at.take().is_some() {
            s.feeds.clear();
        }
        if !jobs.is_empty() {
            s.active.clear();
            for job in jobs {
                for (name, row) in job.rows() {
                    if row.status == Status::Running {
                        s.active.push(name.into());
                    }
                    s.feeds.insert(name.into(), row.clone());
                }
            }
        }
        s.write(self.path)
    }
    fn heartbeat(&self) -> io::Result<()> {
        while !self.done.load(Relaxed) {
            thread::park_timeout(Duration::from_millis(100));
            let mut s = self
                .snapshot
                .lock()
                .map_err(|_| io::Error::other("status unavailable"))?;
            let stopping = self.stop.load(Relaxed) && s.phase != "stopping";
            let interval = if s.active.is_empty() { 10 } else { 1 };
            if stopping || now()?.abs_diff(s.updated_at) >= interval {
                if stopping {
                    s.phase = "stopping";
                }
                s.dropped_logs = self.monitor.dropped();
                s.metrics = self.monitor.telemetry.snapshot();
                s.write(self.path)?;
            }
        }
        Ok(())
    }
}

/// Only a writer holding the root lock may supersede a previous running state.
pub fn configuration_failed(root: &Root) -> io::Result<()> {
    let path = root.path().join("run/status.json");
    let mut snapshot = Snapshot::recovering(&path, now()?);
    snapshot.phase = "failed";
    snapshot.failure = Some("invalid_configuration");
    snapshot.write(&path)
}

/// Run under the CLI's exclusive root lock until signalled or storage is uncertain.
pub fn run(
    root: &mut Root,
    catalog: &Catalog,
    bind: Option<SocketAddr>,
    stop: Arc<AtomicBool>,
) -> io::Result<()> {
    let path = root.path().join("run/status.json");
    let mut snapshot = Snapshot::recovering(&path, now()?);
    snapshot.write(&path)?;
    let monitor = match Monitor::start(root, bind) {
        Ok(m) => m,
        Err(e) => {
            snapshot.phase = "failed";
            snapshot.failure = Some("status_listener");
            snapshot.write(&path)?;
            return Err(e);
        }
    };
    snapshot.address = monitor.address();
    snapshot.write(&path)?;
    let mut reporter = Reporter {
        path: &path,
        snapshot: Mutex::new(snapshot),
        monitor,
        stop: &stop,
        done: AtomicBool::new(false),
    };
    reporter.monitor.event("recovering", None, now()?);
    let result = thread::scope(|scope| {
        struct Done<'a>(&'a AtomicBool);
        impl Drop for Done<'_> {
            fn drop(&mut self) {
                self.0.store(true, Relaxed);
            }
        }
        let heartbeat = thread::Builder::new().spawn_scoped(scope, || {
            let result = reporter.heartbeat();
            if result.is_err() {
                stop.store(true, Relaxed);
            }
            result
        })?;
        let done = Done(&reporter.done);
        let result = serve(root, catalog, &reporter);
        drop(done);
        heartbeat.thread().unpark();
        heartbeat
            .join()
            .map_err(|_| io::Error::other("heartbeat failed"))??;
        result
    });
    let phase = if result.is_ok() { "stopped" } else { "failed" };
    if let Err(e) = &result {
        let mut snapshot = reporter
            .snapshot
            .lock()
            .map_err(|_| io::Error::other("status unavailable"))?;
        let code = if crate::acquire::manager_failure(e) {
            "artifact_manager_unavailable"
        } else if snapshot.phase == "recovering" {
            "recovery_failed"
        } else {
            "update_failed"
        };
        snapshot.failure = Some(code);
        if !snapshot.feeds.is_empty() {
            let at = snapshot.progress_at;
            snapshot.last_known_at.get_or_insert(at);
        }
        snapshot.active.clear();
        reporter.monitor.event(code, None, now()?);
    }
    reporter.monitor.event(phase, None, now()?);
    reporter.monitor.telemetry.finish();
    reporter.report(phase, &[])?;
    result
}
fn active_failures(jobs: &[Job], time: u64) -> BTreeMap<String, u64> {
    jobs.iter()
        .flat_map(Job::rows)
        .filter_map(|(name, row)| {
            // Without a recorded start only the last change proves elapsed time.
            row.active_failure(time).map(|v| (name.to_owned(), v))
        })
        .collect()
}

#[cfg(test)]
pub(crate) fn replay_failures(
    root: &Root,
    catalog: &Catalog,
    time: u64,
) -> io::Result<BTreeMap<String, u64>> {
    Ok(active_failures(&schedule::load(root, catalog, time)?, time))
}

fn compose(
    root: &mut Root,
    catalog: &Catalog,
    jobs: &[Job],
    reporter: &Reporter,
) -> io::Result<Option<u64>> {
    if catalog.merges.is_empty() {
        return Ok(None);
    }
    let time = now()?;
    let failures = active_failures(jobs, time);
    let start = std::time::Instant::now();
    let report = store::refresh_merges(root, catalog, time, &failures);
    reporter
        .monitor
        .telemetry
        .duration(telemetry::Stage::Merges, diagnostics::micros(start));
    let report = report?;
    reporter
        .snapshot
        .lock()
        .map_err(|_| io::Error::other("status unavailable"))?
        .merges = report.merges;
    reporter.report("running", jobs)?;
    Ok(report.retry.then_some(time + 1))
}
fn serve(root: &mut Root, catalog: &Catalog, reporter: &Reporter) -> io::Result<()> {
    let mut rejected = BTreeMap::new();
    let started = now()?;
    let start = std::time::Instant::now();
    let recovery = store::recover_reporting(root, catalog, &mut io::sink(), |name, html| {
        reporter
            .monitor
            .event("input_rejected", Some(name.as_str()), started);
        rejected.insert(
            name,
            if html {
                diagnostics::Failure::UnexpectedHtml
            } else {
                diagnostics::Failure::InputRejected
            },
        );
    });
    reporter
        .monitor
        .telemetry
        .duration(telemetry::Stage::Recovery, diagnostics::micros(start));
    recovery?;
    let mut jobs = schedule::load_recovered(root, catalog, now()?, &rejected, |name, kind| {
        reporter.monitor.telemetry.settled(
            name.as_str(),
            kind,
            None,
            rejected.get(&name).copied(),
            false,
        )
    })?;
    if catalog.merges.is_empty() {
        reporter.report("running", &jobs)?;
    }
    let mut retry = compose(root, catalog, &jobs, reporter)?;
    reporter.monitor.event("running", None, now()?);
    while !reporter.stop.load(Relaxed) {
        let time = now()?;
        // A feed can cross the archive threshold while waiting for a retry.
        let mut changed = false;
        for job in &mut jobs {
            if job.archive_transition.is_some_and(|at| at <= time) {
                job.refresh_archive(root, catalog, time)?;
                changed = true;
            }
        }
        if changed {
            retry = Some(time);
            reporter.report("running", &jobs)?;
        }
        jobs.sort_by_key(|j| (j.due().unwrap_or(u64::MAX), j.name));
        let due = jobs.partition_point(|j| j.due().is_some_and(|t| t <= time));
        if due == 0 {
            if retry.is_some_and(|t| t <= time) {
                retry = compose(root, catalog, &jobs, reporter)?;
            }
            thread::sleep(Duration::from_millis(100));
            continue;
        }
        // Drain the due set before considering another retry of any member.
        let mut ready = &mut jobs[..due];
        while !ready.is_empty() && !reporter.stop.load(Relaxed) {
            let count = ready
                .iter()
                .take_while(|j| !j.provider && j.children.is_empty())
                .count()
                .max(1);
            let (batch, rest) = ready.split_at_mut(count);
            ready = rest;
            dispatch::run(root, catalog, batch, reporter)?;
            reporter.report("running", batch)?;
        }
        if !reporter.stop.load(Relaxed) {
            retry = compose(root, catalog, &jobs, reporter)?;
        }
    }
    reporter.report("stopping", &jobs)
}

#[cfg(test)]
mod live;
