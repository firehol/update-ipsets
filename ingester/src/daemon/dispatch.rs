use super::{
    now,
    schedule::{Job, ResultKind as Kind},
    Monitor, Reporter,
};
use crate::{
    acquire::{self, Session},
    catalog::{Catalog, Source},
    fetch::Outcome,
    layout::Root,
    provider, store,
};
use iprange_livedb::FeedName;
use std::{io, thread};

fn settle(
    root: &Root,
    name: FeedName,
    source: &Source,
    result: Result<Outcome, acquire::Error>,
) -> io::Result<Kind> {
    match result {
        Ok(Outcome::Unchanged) => Ok(Kind::Unchanged),
        Ok(Outcome::ClockDeferred { previous_stamp }) => Ok(Kind::Deferred(previous_stamp)),
        Ok(Outcome::Accepted { .. }) => {
            match store::apply_serial(root, name, source, &mut io::sink()) {
                Ok(_) => {
                    store::windows_serial(root, name, &mut io::sink())?;
                    Ok(Kind::Applied)
                }
                Err(e) if store::is_rejected(&e) => Ok(Kind::Failed),
                Err(e) => Err(e),
            }
        }
        Err(e) => {
            if e.requires_recovery()
                || root
                    .path()
                    .join("spool/inbox")
                    .join(name.as_str())
                    .try_exists()?
            {
                return Err(io::Error::other("acquisition requires recovery"));
            }
            Ok(Kind::Unavailable)
        }
    }
}

fn artifact(root: &mut Root, catalog: &Catalog, job: &Job) -> io::Result<Vec<(FeedName, Kind)>> {
    let mut session = Session::scheduled(root, job.name, &catalog.artifacts[&job.name])?;
    let mut results = Vec::new();
    for &name in &job.children {
        let source = &catalog.sources[&name];
        let kind = if store::validate_source(source).is_err() {
            Kind::Failed
        } else {
            let state = store::state(root, name)?;
            let result = session.fetch(
                root,
                catalog,
                name,
                source,
                state.as_ref().map(|s| &s.receipt),
            );
            settle(root, name, source, result)?
        };
        results.push((name, kind));
    }
    if !results.iter().any(|(_, r)| matches!(r, Kind::Deferred(_))) {
        session.finish_round(root, job.name)?;
    }
    Ok(results)
}
fn mapping(root: &mut Root, name: FeedName, source: &Source) -> io::Result<Kind> {
    match provider::ingest(root, name, source) {
        Ok(provider::Outcome::Applied(_)) => Ok(Kind::Applied),
        Ok(provider::Outcome::Unchanged(_)) => Ok(Kind::Unchanged),
        Ok(provider::Outcome::ClockDeferred(stamp)) => Ok(Kind::Deferred(stamp)),
        Err(provider::Error::Rejected(_)) => Ok(Kind::Failed),
        Err(provider::Error::Unavailable) => Ok(Kind::Unavailable),
        Err(provider::Error::Recovery(e)) => Err(e),
    }
}
fn complete(
    root: &Root,
    job: &mut Job,
    results: &[(FeedName, Kind)],
    monitor: &Monitor,
) -> io::Result<()> {
    let time = now()?;
    job.finish(root, results, time)?;
    for &(name, kind) in results {
        monitor.event(kind.label(), Some(name.as_str()), time);
    }
    Ok(())
}
pub(super) fn run(
    root: &mut Root,
    catalog: &Catalog,
    batch: &mut [Job],
    reporter: &Reporter,
) -> io::Result<()> {
    let monitor = &reporter.monitor;
    let first = &mut batch[0];
    if !first.children.is_empty() {
        let results = artifact(root, catalog, first)?;
        return complete(root, first, &results, monitor);
    }
    if first.provider {
        let result = mapping(root, first.name, &catalog.sources[&first.name])?;
        return complete(root, first, &[(first.name, result)], monitor);
    }
    let shared = &*root;
    thread::scope(|scope| {
        let (sender, receiver) = std::sync::mpsc::sync_channel(batch.len());
        for (index, job) in batch.iter().enumerate() {
            let name = job.name;
            let source = &catalog.sources[&name];
            let prior = store::state(shared, name)?;
            let sender = sender.clone();
            thread::Builder::new().spawn_scoped(scope, move || {
                let result = store::validate_source(source).ok().map(|_| {
                    acquire::fetch_scheduled(
                        shared,
                        name,
                        source,
                        prior.as_ref().map(|s| &s.receipt),
                    )
                });
                let _ = sender.send((index, result));
            })?;
        }
        drop(sender);
        // Keep publication serialized without waiting for the slowest peer.
        for remaining in (0..batch.len()).rev() {
            let (index, download) = receiver
                .recv()
                .map_err(|_| io::Error::other("acquisition worker failed"))?;
            let job = &mut batch[index];
            let name = job.name;
            let result = match download {
                Some(result) => settle(shared, name, &catalog.sources[&name], result)?,
                None => Kind::Failed,
            };
            complete(shared, job, &[(name, result)], monitor)?;
            if remaining > 0 {
                reporter.report("running", batch)?;
            }
        }
        Ok(())
    })
}
