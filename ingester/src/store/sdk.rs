use super::files;
use iprange_livedb::*;
use serde::{Deserialize, Serialize};
use std::{fmt::Debug, io, path::Path};
pub(crate) fn check<T, E: Debug>(result: std::result::Result<T, E>) -> io::Result<T> {
    result.map_err(|e| io::Error::other(format!("SDK: {e:?}")))
}
pub(crate) fn cancellation() -> CancellationToken {
    CancellationToken::new()
}
pub(super) fn budget() -> TransactionBudget {
    TransactionBudget {
        max_heap_bytes: 64 * 1024 * 1024,
        max_private_pages: 262144,
        max_file_growth_pages: 262144,
        max_open_files: 4,
    }
}
pub(crate) fn immutable_budget() -> ImmutableFeedBudget {
    ImmutableFeedBudget::new(64 * 1024 * 1024, 262144, 262144, 4)
}
pub(crate) fn tag(name: &[u8]) -> ValueTag {
    ValueTag::new(name).expect("constant SDK value tag")
}
#[derive(Serialize, Deserialize)]
struct Creation {
    initialized: bool,
}
pub(super) fn ensure_live(path: &Path, kind: ValueKind, value_tag: ValueTag) -> io::Result<()> {
    let intent = path.with_extension("creation.json");
    let exists = path.try_exists()?;
    let creation = if intent.try_exists()? {
        files::read_json::<Creation>(&intent)?
    } else {
        if exists {
            return Err(io::Error::other("unowned live database; refusing adoption"));
        }
        let c = Creation { initialized: false };
        files::json(&intent, &c)?;
        c
    };
    if creation.initialized && !exists {
        return Err(io::Error::other("initialized live database is missing"));
    }
    if creation.initialized {
        // Normal writer reopen owns crash-tail recovery for an established pair.
        return Ok(());
    }
    let mode = if exists {
        LiveTransitionResolutionMode::Complete
    } else {
        LiveTransitionResolutionMode::Rollback
    };
    let result = check(resolve_interrupted_live_transition(
        path,
        mode,
        &cancellation(),
    ))?;
    if exists {
        match result.status {
            LiveResidueStatus::Ready | LiveResidueStatus::Completed => {}
            LiveResidueStatus::Absent if !creation.initialized => {
                let r = check(initialize_live(path, 4, &cancellation()))?;
                if r.status != LiveTransitionStatus::Initialized {
                    return Err(io::Error::other("live initialization unresolved"));
                }
            }
            _ => return Err(io::Error::other("live transition unresolved")),
        }
    } else {
        if !matches!(
            result.status,
            LiveResidueStatus::Absent | LiveResidueStatus::Removed
        ) {
            return Err(io::Error::other("new live creation residue unresolved"));
        }
        create_pair(path, kind, value_tag)?;
    }
    if !creation.initialized {
        files::json(&intent, &Creation { initialized: true })?;
    }
    Ok(())
}
fn create_pair(path: &Path, kind: ValueKind, value_tag: ValueTag) -> io::Result<()> {
    let r = check(create_live(
        path,
        AddressFamily::Ipv4,
        kind,
        StructureKind::None,
        value_tag,
        4,
        &cancellation(),
        false,
    ))?;
    if r.state != CreationState::Created {
        return Err(io::Error::other("live creation not confirmed"));
    }
    Ok(())
}

// The private importer syncs the containing directory after all files close.
pub(super) fn mark_import_live(path: &Path) -> io::Result<()> {
    super::import::private_json(
        &path.with_extension("creation.json"),
        &Creation { initialized: true },
    )
}

pub(super) fn writer(path: &Path) -> io::Result<Writer> {
    check(LiveWriter::open(path, budget(), &cancellation())).map(Writer)
}
pub(super) fn committed(result: CommitResult) -> io::Result<()> {
    if result.durability != CommitDurability::Committed || result.cause.is_some() {
        return Err(io::Error::other(
            "SDK commit is not confirmed; recovery required",
        ));
    }
    Ok(())
}
pub(super) fn close(writer: &mut LiveWriter) -> io::Result<()> {
    let result = check(writer.close())?;
    if result.outcome != CloseOutcome::Closed {
        return Err(io::Error::other("SDK writer close incomplete"));
    }
    Ok(())
}
pub(super) fn metadata(writer: &mut LiveWriter, bytes: &[u8]) -> io::Result<()> {
    check(writer.set_metadata_json(bytes, &cancellation()))?;
    committed(check(writer.commit(&cancellation()))?)
}
/// Reconcile a retained immutable reservation before opening or rebuilding.
pub(crate) fn recover_publication(path: &Path) -> io::Result<()> {
    recover_destination(path)?;
    let directory = path
        .parent()
        .ok_or_else(|| io::Error::other("publication parent missing"))?;
    sweep_outputs(directory)
}

pub(crate) fn recover_provider_generation(
    directory: &Path,
    ipv4: bool,
    ipv6: bool,
) -> io::Result<()> {
    // A prepared sibling may still need its private output to complete publication.
    for (file, supplied) in [("ipv4.v4", ipv4), ("ipv6.v4", ipv6)] {
        if supplied {
            recover_destination(&directory.join(file))?;
        }
    }
    check(publication::list_abandoned_reservation_artifacts(
        directory,
        &cancellation(),
        &mut |entry: &publication::AbandonedReservationEntry| {
            let removed = publication::remove_abandoned_reservation_artifact(
                directory,
                entry.directory_identity,
                entry.publication_attempt_id,
                entry.artifact_identity,
                &cancellation(),
            )?;
            if removed.cleanup_state != publication::CleanupState::Clean {
                return Err(Error::CleanupConflict("reservation cleanup incomplete"));
            }
            Ok(publication::AbandonedReservationSinkControl::Continue)
        },
    ))?;
    sweep_outputs(directory)
}

fn sweep_outputs(directory: &Path) -> io::Result<()> {
    // Root ownership certifies no constructor is active in this directory.
    check(publication::list_abandoned_publication_temps(
        directory,
        &cancellation(),
        &mut |entry: &publication::AbandonedPublicationTempEntry| {
            let result = publication::remove_abandoned_publication_temp(
                directory,
                entry.directory_identity,
                entry.publication_attempt_id,
                entry.artifact_identity,
                entry.tuple,
                entry.digest,
                &cancellation(),
            )?;
            if result.cleanup_state != publication::CleanupState::Clean {
                return Err(Error::CleanupConflict(
                    "abandoned publication cleanup incomplete",
                ));
            }
            Ok(publication::AbandonedPublicationTempSinkControl::Continue)
        },
    ))?;
    Ok(())
}
fn recover_destination(path: &Path) -> io::Result<()> {
    let inspection = check(inspect_publication_residue(path, &cancellation()))?;
    match inspection.coordination {
        PublicationResidueCoordination::Absent => return Ok(()),
        PublicationResidueCoordination::Unselectable => {
            let handle = inspection.handle.ok_or_else(|| {
                io::Error::other("unselectable publication has no removal authority")
            })?;
            let removed = check(remove_publication_residue(handle, &cancellation()))?;
            if removed.later_coordination != PublicationResidueCoordination::Absent
                || removed.cleanup_state() != publication::CleanupState::Clean
            {
                return Err(io::Error::other("publication residue cleanup incomplete"));
            }
            return Ok(());
        }
        PublicationResidueCoordination::LiveSidecar => {
            return Err(io::Error::other("immutable target has live coordination"))
        }
        PublicationResidueCoordination::PublicationReservation => {}
    }
    let result = resolve_publication(
        path,
        None,
        PublicationResolutionMode::Complete,
        &cancellation(),
    );
    match result {
        Ok(result)
            if result.publication != PublicationStatus::OutcomeUnknown
                && result.cleanup_state() == publication::CleanupState::Clean =>
        {
            Ok(())
        }
        Ok(_) => Err(io::Error::other("immutable publication unresolved")),
        Err(error) => Err(io::Error::other(format!("publication recovery: {error:?}"))),
    }
}

pub(super) struct Writer(LiveWriter);
impl std::ops::Deref for Writer {
    type Target = LiveWriter;
    fn deref(&self) -> &LiveWriter {
        &self.0
    }
}
impl std::ops::DerefMut for Writer {
    fn deref_mut(&mut self) -> &mut LiveWriter {
        &mut self.0
    }
}
impl Drop for Writer {
    fn drop(&mut self) {
        let _ = self.0.close();
    }
}
pub(super) struct Reader(LiveReader);
impl std::ops::Deref for Reader {
    type Target = LiveReader;
    fn deref(&self) -> &LiveReader {
        &self.0
    }
}
impl std::ops::DerefMut for Reader {
    fn deref_mut(&mut self) -> &mut LiveReader {
        &mut self.0
    }
}
impl Drop for Reader {
    fn drop(&mut self) {
        let _ = self.0.close();
    }
}
pub(super) fn reader(path: &Path) -> io::Result<Reader> {
    check(LiveReader::open(path, &cancellation())).map(Reader)
}
pub(super) fn close_reader(reader: &mut Reader) -> io::Result<()> {
    if check(reader.close())?.outcome != CloseOutcome::Closed {
        return Err(io::Error::other("SDK reader close incomplete"));
    }
    Ok(())
}
pub(super) fn finish(workflow: FinishedWorkflow<'_>, bytes: &[u8]) -> io::Result<bool> {
    match workflow {
        FinishedWorkflow::Changed(mut p) => {
            check(p.set_metadata_json(bytes))?;
            committed(check(p.commit())?)?;
            Ok(true)
        }
        FinishedWorkflow::NoChange(_) => Ok(false),
    }
}

pub(super) fn require_shared_read() -> io::Result<()> {
    if iprange_livedb::creator_only_requested() {
        return Err(std::io::Error::other(
            "IPRANGE_CREATOR_ONLY conflicts with ingester shared-read policy",
        ));
    }
    Ok(())
}
