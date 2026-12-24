//! Preserve rejected evidence before releasing the active application slot.
use super::*;
use sha2::{Digest, Sha256};

#[derive(Debug)]
struct Rejected {
    html: bool,
}
impl std::fmt::Display for Rejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("input rejected; body and intent retained in quarantine")
    }
}
impl std::error::Error for Rejected {}
pub fn is_rejected(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|inner| inner.is::<Rejected>())
}
pub(crate) fn rejected_html(error: &io::Error) -> bool {
    error
        .get_ref()
        .and_then(|e| e.downcast_ref::<Rejected>())
        .is_some_and(|e| e.html)
}
pub(super) fn is_html(reason: &str) -> bool {
    reason == crate::extract::UNEXPECTED_HTML
}
pub(super) fn reported(reason: &str) -> io::Error {
    io::Error::other(Rejected {
        html: is_html(reason),
    })
}
fn key(intent: &Intent) -> io::Result<String> {
    let bytes = serde_json::to_vec(&(
        &intent.id.feed,
        &intent.id.hash,
        intent.id.policy_version,
        &intent.processors,
    ))
    .map_err(io::Error::other)?;
    Ok(crate::hash::hex(&Sha256::digest(bytes)))
}
fn validate_intent(paths: &Paths, intent: &Intent) -> io::Result<()> {
    if intent.id.feed != paths.feed.as_str()
        || intent.parent.is_some()
        || intent.id.policy_version != 1
        || intent.receipt.hash != intent.id.hash
        || intent.receipt.stamp != intent.id.stamp
    {
        return Err(io::Error::other("invalid rejection identity"));
    }
    Ok(())
}
fn archive_matches(paths: &Paths, intent: &Intent, archive: &Path) -> io::Result<bool> {
    if !archive.join("record.json").try_exists()? {
        return Ok(false);
    }
    let saved: Intent = files::read_json(&archive.join("record.json"))?;
    validate_intent(paths, &saved)?;
    if key(&saved)? != key(intent)? || ledger::digest(&archive.join("body"))?.1 != saved.id.hash {
        return Err(io::Error::other("quarantine evidence mismatch"));
    }
    Ok(true)
}
pub(super) fn known(paths: &Paths, intent: &Intent) -> io::Result<bool> {
    archive_matches(
        paths,
        intent,
        &paths.dir.join("quarantine").join(key(intent)?),
    )
}
pub(super) fn explanation(paths: &Paths, intent: &Intent) -> io::Result<String> {
    let path = paths
        .dir
        .join("quarantine")
        .join(key(intent)?)
        .join("reason.json");
    read_reason(&path)
}
fn read_reason(path: &Path) -> io::Result<String> {
    if !path.try_exists()? {
        return Ok("previously rejected input".into());
    }
    let reason: String = files::read_json(path)?;
    if reason.is_empty() || reason.len() > 256 || reason.chars().any(char::is_control) {
        return Err(io::Error::other("invalid quarantine reason"));
    }
    Ok(reason)
}
pub(super) fn begin(paths: &Paths, intent: &Intent, reason: &str) -> io::Result<()> {
    validate_intent(paths, intent)?;
    files::json(&paths.apply.join("reason.json"), &reason)?;
    checkpoint("reject.reason");
    files::json(&paths.apply.join("rejected.json"), intent)?;
    checkpoint("reject.marker");
    finish(paths).map(drop)
}
pub(super) fn finish(paths: &Paths) -> io::Result<String> {
    let intent: Intent = files::read_json(&paths.apply.join("rejected.json"))?;
    validate_intent(paths, &intent)?;
    let active_intent = paths.apply.join("intent.json");
    let has_intent = active_intent.try_exists()?;
    if has_intent && files::read_json::<Intent>(&active_intent)? != intent {
        return Err(io::Error::other(
            "rejection marker conflicts with accepted intent",
        ));
    }
    if paths.current.try_exists()? {
        let reader = sdk::check(ImmutableReader::open(&paths.current))?;
        if decode_identity(sdk::check(reader.metadata_json())?)?.as_ref() == Some(&intent.id) {
            return Err(io::Error::other(
                "rejection cannot discard a published update",
            ));
        }
    }
    let residue = sdk::check(inspect_publication_residue(
        &paths.current,
        &sdk::cancellation(),
    ))?;
    if residue.coordination != PublicationResidueCoordination::Absent {
        return Err(io::Error::other("rejection publication state is uncertain"));
    }
    const ACTIVE: &[&str] = &[
        "intent.json",
        "intent.pending",
        "parse.json",
        "parse.pending",
        "filter.json",
        "filter.pending",
        "rejected.json",
        "rejected.pending",
        "reason.json",
        "reason.pending",
    ];
    for entry in fs::read_dir(&paths.apply)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() || !ACTIVE.iter().any(|name| entry.file_name() == *name) {
            return Err(io::Error::other("unexpected state in rejected application"));
        }
    }
    let quarantine = files::dir(&paths.dir, "quarantine")?;
    let archive = files::dir(&quarantine, &key(&intent)?)?;
    let reason_path = paths.apply.join("reason.json");
    let reason = if reason_path.try_exists()? {
        read_reason(&reason_path)?
    } else {
        read_reason(&archive.join("reason.json"))?
    };
    if !archive_matches(paths, &intent, &archive)? {
        if !has_intent {
            return Err(io::Error::other(
                "rejection lacks an accepted intent or retained evidence",
            ));
        }
        if ledger::digest(&paths.inbox.join("body"))?.1 != intent.id.hash {
            return Err(io::Error::other("rejected inbox checksum mismatch"));
        }
        let pending = archive.join("body.pending");
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut body = options.open(&pending)?;
        io::copy(&mut File::open(paths.inbox.join("body"))?, &mut body)?;
        body.sync_all()?;
        drop(body);
        checkpoint("reject.copy");
        fs::rename(&pending, archive.join("body"))?;
        crate::layout::sync_dir(&archive)?;
        files::json(&archive.join("record.json"), &intent)?;
    }
    if !archive.join("reason.json").try_exists()? {
        files::json(&archive.join("reason.json"), &reason)?;
    }
    checkpoint("reject.archive");
    // Validate the retained copy before any removal, including resumed cleanup.
    if !archive_matches(paths, &intent, &archive)? {
        return Err(io::Error::other("quarantine evidence missing"));
    }
    if paths.inbox.try_exists()? {
        if paths.inbox.join("receipt.json").try_exists()? {
            let receipt: Receipt = files::read_json(&paths.inbox.join("receipt.json"))?;
            if receipt != intent.receipt {
                return Err(io::Error::other("rejected inbox identity changed"));
            }
            if paths.inbox.join("body").try_exists()?
                && ledger::digest(&paths.inbox.join("body"))?.1 != intent.id.hash
            {
                return Err(io::Error::other("rejected inbox body changed"));
            }
            files::remove(&paths.inbox.join("body"))?;
            checkpoint("reject.body");
            files::remove(&paths.inbox.join("receipt.json"))?;
            checkpoint("reject.receipt");
        }
        // Unknown contents fail closed; no recursive deletion is used.
        fs::remove_dir(&paths.inbox)?;
        crate::layout::sync_dir(paths.inbox.parent().expect("inbox parent"))?;
    }
    for name in ACTIVE.iter().filter(|&&name| name != "rejected.json") {
        files::remove(&paths.apply.join(name))?;
    }
    checkpoint("reject.active");
    files::remove(&paths.apply.join("rejected.json"))?;
    checkpoint("reject.done");
    fs::remove_dir(&paths.apply)?;
    crate::layout::sync_dir(&paths.dir)?;
    Ok(reason)
}
