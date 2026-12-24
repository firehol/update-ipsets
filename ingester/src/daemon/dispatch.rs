use super::{
    diagnostics::{micros, Failure},
    now,
    schedule::Row,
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
use std::{io, thread, time::Instant};

fn settle(
    root: &Root,
    name: FeedName,
    source: &Source,
    result: Result<Outcome, acquire::Error>,
    row: &mut Row,
) -> io::Result<Kind> {
    match result {
        Ok(Outcome::Unchanged) => Ok(Kind::Unchanged),
        Ok(Outcome::ClockDeferred { previous_stamp }) => Ok(Kind::Deferred(previous_stamp)),
        Ok(Outcome::Accepted { .. }) => {
            let start = Instant::now();
            let applied = store::apply_serial(root, name, source, &mut io::sink());
            row.timings.get_or_insert_default().processing_us = Some(micros(start));
            match applied {
                Ok(_) => {
                    let start = Instant::now();
                    store::windows_serial(root, name, &mut io::sink())?;
                    row.timings.get_or_insert_default().windows_us = Some(micros(start));
                    Ok(Kind::Applied)
                }
                Err(e) if store::is_rejected(&e) => {
                    row.error = Some(rejection(&e));
                    Ok(Kind::Rejected)
                }
                Err(e) => Err(e),
            }
        }
        Err(e) => {
            if let acquire::Error::Artifact(err) = e {
                return Err(err);
            }
            if e.requires_recovery()
                || root
                    .path()
                    .join("spool/inbox")
                    .join(name.as_str())
                    .try_exists()?
            {
                return Err(io::Error::other("acquisition requires recovery"));
            }
            row.error = Some(Failure::from(&e));
            Ok(Kind::Unavailable)
        }
    }
}

fn rejection(error: &io::Error) -> Failure {
    if store::rejected_html(error) {
        Failure::UnexpectedHtml
    } else {
        Failure::InputRejected
    }
}

fn artifact(
    root: &mut Root,
    catalog: &Catalog,
    job: &mut Job,
) -> io::Result<Vec<(FeedName, Kind)>> {
    let mut session = Session::scheduled(root, job.name, &catalog.artifacts[&job.name])?;
    let mut results = Vec::new();
    for index in 0..job.children.len() {
        let name = job.children[index];
        let source = &catalog.sources[&name];
        let kind = if store::validate_source(source).is_err() {
            Kind::Failed
        } else {
            let state = store::state(root, name)?;
            let start = Instant::now();
            let result = session.fetch(
                root,
                catalog,
                name,
                source,
                state.as_ref().map(|s| &s.receipt),
            );
            let row = job.row_mut(name);
            row.timings.get_or_insert_default().acquisition_us = Some(micros(start));
            settle(root, name, source, result, row)?
        };
        results.push((name, kind));
    }
    if !results.iter().any(|(_, r)| matches!(r, Kind::Deferred(_))) {
        session.finish_round(root, job.name)?;
    }
    Ok(results)
}
fn mapping(root: &mut Root, name: FeedName, source: &Source, row: &mut Row) -> io::Result<Kind> {
    match provider::ingest(root, name, source) {
        Ok(provider::Outcome::Applied(_)) => Ok(Kind::Applied),
        Ok(provider::Outcome::Unchanged(_)) => Ok(Kind::Unchanged),
        Ok(provider::Outcome::ClockDeferred(stamp)) => Ok(Kind::Deferred(stamp)),
        Err(provider::Error::Rejected(_)) => {
            row.error = Some(Failure::ProviderRejected);
            Ok(Kind::Failed)
        }
        Err(provider::Error::Unavailable) => {
            row.error = Some(Failure::ProviderUnavailable);
            Ok(Kind::Unavailable)
        }
        Err(provider::Error::Acquisition(error)) => {
            row.error = Some(Failure::from(&error));
            Ok(Kind::Unavailable)
        }
        Err(provider::Error::Recovery(e)) => Err(e),
    }
}
fn complete(
    root: &Root,
    catalog: &Catalog,
    job: &mut Job,
    results: &[(FeedName, Kind)],
    monitor: &Monitor,
) -> io::Result<()> {
    let time = now()?;
    job.finish(root, catalog, results, time)?;
    let shared = !job.children.is_empty();
    if shared {
        let failed = results
            .iter()
            .any(|(_, kind)| matches!(kind, Kind::Unavailable | Kind::Rejected | Kind::Failed));
        monitor
            .telemetry
            .parent(job.name.as_str(), job.parent_timing(), failed);
    }
    for &(name, kind) in results {
        monitor.settled(name.as_str(), kind, job.row_mut(name), shared, time);
    }
    Ok(())
}
fn admit(root: &Root, jobs: &mut [Job], reporter: &Reporter) -> io::Result<()> {
    let time = now()?;
    for job in jobs {
        job.begin(root, time)?;
        reporter
            .monitor
            .event("started", Some(job.name.as_str()), time);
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
    if !batch[0].children.is_empty() || batch[0].provider {
        admit(root, batch, reporter)?;
        reporter.report("running", batch)?;
    }
    let first = &mut batch[0];
    if !first.children.is_empty() {
        let results = artifact(root, catalog, first)?;
        return complete(root, catalog, first, &results, monitor);
    }
    if first.provider {
        let name = first.name;
        let result = mapping(root, name, &catalog.sources[&name], first.row_mut(name))?;
        return complete(root, catalog, first, &[(first.name, result)], monitor);
    }
    let shared = &*root;
    let mut pending = store::Batch::default();
    let mut indices = Vec::new();
    for start in (0..batch.len()).step_by(4) {
        let end = batch.len().min(start + 4);
        if reporter.stop.load(super::Relaxed) {
            break;
        }
        admit(shared, &mut batch[start..end], reporter)?;
        reporter.report("running", &batch[..end])?;
        thread::scope(|scope| {
            let (sender, receiver) = std::sync::mpsc::sync_channel(end - start);
            for (index, job) in batch.iter().enumerate().take(end).skip(start) {
                let name = job.name;
                let source = &catalog.sources[&name];
                let prior = store::state(shared, name)?;
                let sender = sender.clone();
                thread::Builder::new().spawn_scoped(scope, move || {
                    let start = Instant::now();
                    let transfer = std::sync::Arc::<crate::fetch::Transfer>::default();
                    let result = store::validate_source(source).ok().map(|_| {
                        acquire::fetch_measured(
                            shared,
                            name,
                            source,
                            prior.as_ref().map(|s| &s.receipt),
                            Some(transfer.clone()),
                        )
                    });
                    let elapsed = micros(start);
                    monitor.telemetry.download(&transfer);
                    let _ = sender.send((index, result, elapsed));
                })?;
            }
            drop(sender);
            // Keep publication serialized without waiting for the slowest peer.
            for remaining in (start..end).rev() {
                let (index, download, acquisition_us) = receiver
                    .recv()
                    .map_err(|_| io::Error::other("acquisition worker failed"))?;
                let name = batch[index].name;
                let source = &catalog.sources[&name];
                #[cfg(test)]
                if let Some(Err(e)) = &download {
                    eprintln!("acquisition {} {}", name.as_str(), e);
                }
                let row = batch[index].row_mut(name);
                if download.is_some() {
                    row.timings.get_or_insert_default().acquisition_us = Some(acquisition_us);
                }
                let result = match download {
                    Some(Ok(Outcome::Accepted { .. })) => {
                        let start = Instant::now();
                        let staged = pending.stage(shared, name, source);
                        row.timings.get_or_insert_default().processing_us = Some(micros(start));
                        match staged {
                            Ok(()) => {
                                indices.push(index);
                                if pending.len() >= catalog.health.commit_batch_size {
                                    flush(
                                        shared,
                                        catalog,
                                        batch,
                                        &mut pending,
                                        &mut indices,
                                        monitor,
                                    )?;
                                }
                                None
                            }
                            Err(e) if store::is_rejected(&e) => {
                                row.error = Some(rejection(&e));
                                Some(Kind::Rejected)
                            }
                            Err(e) => return Err(e),
                        }
                    }
                    Some(result) => Some(settle(shared, name, source, result, row)?),
                    None => Some(Kind::Failed),
                };
                if let Some(result) = result {
                    complete(
                        shared,
                        catalog,
                        &mut batch[index],
                        &[(name, result)],
                        monitor,
                    )?;
                }
                if remaining > start {
                    reporter.report("running", &batch[..end])?;
                }
            }
            Ok(())
        })?;
        reporter.report("running", &batch[..end])?;
    }
    flush(shared, catalog, batch, &mut pending, &mut indices, monitor)
}

fn flush(
    root: &Root,
    catalog: &Catalog,
    jobs: &mut [Job],
    pending: &mut store::Batch,
    indices: &mut Vec<usize>,
    monitor: &Monitor,
) -> io::Result<()> {
    if indices.is_empty() {
        return Ok(());
    }
    let start = Instant::now();
    pending.publish(root)?;
    let publish_us = micros(start);
    monitor.telemetry.duration(
        super::telemetry::Stage::Publication(indices.len()),
        publish_us,
    );
    for index in indices.drain(..) {
        let job = &mut jobs[index];
        let name = job.name;
        let start = Instant::now();
        store::windows_serial(root, name, &mut io::sink())?;
        let timing = job.row_mut(name).timings.get_or_insert_default();
        timing.batch_publish_us = Some(publish_us);
        timing.windows_us = Some(micros(start));
        complete(root, catalog, job, &[(name, Kind::Applied)], monitor)?;
    }
    Ok(())
}
