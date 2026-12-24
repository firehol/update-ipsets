//! Replay only journal-owned provider work; preserve ambiguous storage failures.
use super::{
    acquisition,
    publish::{self, Intent},
    *,
};
use crate::{
    layout::{directory, sync_dir, Root},
    store::files,
};
use iprange_livedb::FeedName;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io,
    path::Path,
};

pub fn recover(root: &mut Root) -> io::Result<()> {
    for subdir in [
        "data",
        "data/providers",
        "spool/provider-inputs",
        "spool/provider-work",
        "spool/work",
        "spool/work/providers",
    ] {
        match fs::symlink_metadata(root.path().join(subdir)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
            Ok(meta) if !meta.is_dir() => return Err(io::Error::other("invalid provider root")),
            Ok(_) => (),
        }
    }
    let providers = root.path().join("data/providers");
    if !providers.try_exists()? {
        return acquisition::recover_inputs(root);
    }
    for entry in fs::read_dir(providers)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            return Err(io::Error::other("invalid provider namespace"));
        }
        let raw = entry.file_name();
        let name = FeedName::new(
            raw.to_str()
                .ok_or_else(|| io::Error::other("invalid provider name"))?,
        )
        .map_err(io::Error::other)?;
        entries(
            &entry.path(),
            &[
                "current.json",
                "current.pending",
                "attempt.json",
                "attempt.pending",
                "schedule.json",
                "schedule.pending",
            ],
            &["apply", "generations", "quarantine"],
        )?;
        let apply = entry.path().join("apply");
        entries(&apply, JOURNAL, &[])?;
        if apply.join("done.json").try_exists()? && apply.join("rejected.json").try_exists()? {
            return Err(io::Error::other("conflicting provider outcomes"));
        }
        if apply.try_exists()? {
            sync_dir(&apply)?;
            for subdir in ["spool/provider-work", "spool/work/providers"] {
                let work = root.path().join(subdir).join(name.as_str());
                if work.is_symlink() {
                    return Err(io::Error::other("invalid provider workspace"));
                }
            }
        }
        if apply.join("rejected.json").try_exists()? {
            let intent: Intent = files::read_json(&apply.join("rejected.json"))?;
            let _locks = acquisition::lock_replay(root, name, &intent.manifest)?;
            reject(root, name, &intent, None)?;
        } else if apply.join("done.json").try_exists()? {
            let expected: Manifest = files::read_json(&apply.join("done.json"))?;
            let _locks = acquisition::lock_replay(root, name, &expected)?;
            finish(root, name)?;
        } else if apply.join("intent.json").try_exists()? {
            let intent: Intent = files::read_json(&apply.join("intent.json"))?;
            let _locks = acquisition::lock_replay(root, name, &intent.manifest)?;
            if publish::current(root, name)?.as_ref() == Some(&intent.manifest) {
                // The selection is authoritative even if disposable inputs disappeared.
                let _ = publish::open(root, name)?
                    .ok_or_else(|| io::Error::other("provider selection missing"))?;
                sync_dir(&entry.path())?;
                files::json(&apply.join("done.json"), &intent.manifest)?;
                finish(root, name)?;
                continue;
            }
            let bodies = acquisition::components(root, name, intent.manifest.inputs.len());
            match publish::apply_intent(root, name, &intent, &bodies) {
                Ok(_) => finish(root, name)?,
                Err(e) => match crate::extract::input_failure(&e) {
                    Some(reason) => reject(root, name, &intent, Some(reason))?,
                    None => return Err(e),
                },
            }
        } else {
            require_idle(root, name)?;
            acquisition::interrupted(root, name)?;
            entries(&apply, &["intent.pending"], &[])?;
            files::remove(&apply.join("intent.pending"))?;
        }
    }
    acquisition::recover_inputs(root)
}
pub(super) fn entries(dir: &Path, files: &[&str], dirs: &[&str]) -> io::Result<()> {
    match fs::symlink_metadata(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
        Ok(meta) if !meta.is_dir() => return Err(io::Error::other("invalid provider directory")),
        Ok(_) => (),
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let names = if kind.is_file() {
            files
        } else if kind.is_dir() {
            dirs
        } else {
            &[]
        };
        if !names.iter().any(|n| entry.file_name() == *n) {
            return Err(io::Error::other("unowned provider journal entry"));
        }
    }
    Ok(())
}
pub(super) fn require_idle(root: &Root, name: FeedName) -> io::Result<()> {
    for subdir in ["spool/provider-work", "spool/work/providers"] {
        entries(&root.path().join(subdir).join(name.as_str()), &[], &[])?;
    }
    let dir = root.path().join("data/providers").join(name.as_str());
    if dir.join("current.pending").try_exists()? {
        return Err(io::Error::other("provider selection without intent"));
    }
    Ok(())
}
const JOURNAL: &[&str] = &[
    "intent.json",
    "intent.pending",
    "done.json",
    "done.pending",
    "rejected.json",
    "rejected.pending",
    "reason.json",
    "reason.pending",
];
fn clear_workspace(root: &Root, name: FeedName) -> io::Result<()> {
    super::mmdb::clear_owned(root, name)?;
    let work = root.path().join("spool/provider-work").join(name.as_str());
    if work.try_exists()? {
        publish::clear_work(&work)?;
    }
    Ok(())
}
fn cleanup(root: &Root, name: FeedName, marker: &str) -> io::Result<()> {
    let apply = root
        .path()
        .join("data/providers")
        .join(name.as_str())
        .join("apply");
    entries(&apply, JOURNAL, &[])?;
    clear_workspace(root, name)?;
    for file in JOURNAL.iter().filter(|&&file| file != marker) {
        files::remove(&apply.join(file))?;
    }
    publish::checkpoint("cleanup");
    files::remove(&apply.join(marker))?;
    Ok(())
}
pub(super) fn finish(root: &Root, name: FeedName) -> io::Result<()> {
    let apply = root
        .path()
        .join("data/providers")
        .join(name.as_str())
        .join("apply");
    if !apply.join("done.json").try_exists()? {
        if apply.join("intent.json").try_exists()? {
            return Err(io::Error::other("provider application is unresolved"));
        }
        return Ok(());
    }
    let expected: Manifest = files::read_json(&apply.join("done.json"))?;
    let actual = publish::open(root, name)?
        .ok_or_else(|| io::Error::other("completed provider has no selection"))?;
    if actual.manifest != expected {
        return Err(io::Error::other("completed provider identity mismatch"));
    }
    let intent = apply
        .join("intent.json")
        .try_exists()?
        .then(|| files::read_json::<Intent>(&apply.join("intent.json")))
        .transpose()?;
    if intent.as_ref().is_some_and(|i| i.manifest != expected) {
        return Err(io::Error::other("completed provider intent mismatch"));
    }
    super::bundle::verify(root, name, &expected)?;
    sync_dir(apply.parent().unwrap())?;
    acquisition::settled(root, name, &expected, "success")?;
    if let Some(i) = intent {
        super::bundle::retire(root, name, &i)?;
    }
    cleanup(root, name, "done.json")
}
fn quarantine_key(m: &Manifest) -> io::Result<String> {
    Ok(crate::hash::hex(&Sha256::digest(
        serde_json::to_vec(&(m.schema, &m.kind, &m.settings_hash, &m.inputs))
            .map_err(io::Error::other)?,
    )))
}

pub(super) fn check_settlement(root: &Root, name: FeedName, m: &Manifest) -> io::Result<()> {
    if publish::open(root, name)?.is_some_and(|reader| reader.manifest == *m) {
        return super::bundle::verify(root, name, m);
    }
    let archive = root
        .path()
        .join("data/providers")
        .join(name.as_str())
        .join("quarantine")
        .join(quarantine_key(m)?);
    let intent: Intent = files::read_json(&archive.join("intent.json"))?;
    publish::valid_manifest(name, &intent.manifest)?;
    if quarantine_key(&intent.manifest)? != quarantine_key(m)? {
        return Err(io::Error::other(
            "provider settlement has no matching rejection",
        ));
    }
    let reason: String = files::read_json(&archive.join("reason.json"))?;
    if reason.len() > 256 || reason.chars().any(char::is_control) {
        return Err(io::Error::other(
            "invalid archived provider rejection reason",
        ));
    }
    for (i, c) in m.inputs.iter().enumerate() {
        if publish::hash_file(&archive.join(format!("component{i}")))? != c.hash {
            return Err(io::Error::other("provider quarantine checksum mismatch"));
        }
    }
    Ok(())
}

pub(super) fn reject(
    root: &Root,
    name: FeedName,
    intent: &Intent,
    reason: Option<&str>,
) -> io::Result<()> {
    publish::valid_manifest(name, &intent.manifest)?;
    if publish::current(root, name)?.is_some_and(|selected| selected.stamp >= intent.manifest.stamp)
    {
        return Err(io::Error::other(
            "cannot reject selected provider generation",
        ));
    }
    let dir = root.path().join("data/providers").join(name.as_str());
    let apply = dir.join("apply");
    if apply.join("intent.json").try_exists()?
        && files::read_json::<Intent>(&apply.join("intent.json"))? != *intent
    {
        return Err(io::Error::other("provider rejection intent mismatch"));
    }
    if let Some(reason) = reason {
        files::json(&apply.join("reason.json"), &reason)?;
        files::json(&apply.join("rejected.json"), intent)?;
        publish::checkpoint("rejected");
    }
    // The durable rejection owns transient decode files. Release their quota
    // before copying accepted components to the permanent evidence archive.
    clear_workspace(root, name)?;
    let key = quarantine_key(&intent.manifest)?;
    let quarantine = directory(&dir, "quarantine")?;
    let archive = directory(&quarantine, &key)?;
    let mut allowed = vec![
        "intent.json",
        "intent.pending",
        "reason.json",
        "reason.pending",
        "component0",
        "component0.pending",
    ];
    if intent.manifest.inputs.len() == 2 {
        allowed.extend(["component1", "component1.pending"]);
    }
    entries(&archive, &allowed, &[])?;
    let archived = archive.join("intent.json");
    if archived.try_exists()? {
        let original: Intent = files::read_json(&archived)?;
        publish::valid_manifest(name, &original.manifest)?;
        if original.manifest.inputs != intent.manifest.inputs
            || original.manifest.kind != intent.manifest.kind
            || original.manifest.settings_hash != intent.manifest.settings_hash
        {
            return Err(io::Error::other("provider quarantine intent mismatch"));
        }
    }
    let reason_path = if apply.join("reason.json").try_exists()? {
        apply.join("reason.json")
    } else {
        archive.join("reason.json")
    };
    let reason: String = files::read_json(&reason_path)?;
    if reason.len() > 256 || reason.chars().any(char::is_control) {
        return Err(io::Error::other("invalid provider rejection reason"));
    }
    let bodies = acquisition::components(root, name, intent.manifest.inputs.len());
    for (i, (component, body)) in intent.manifest.inputs.iter().zip(bodies).enumerate() {
        let dest = archive.join(format!("component{i}"));
        if !dest.try_exists()? {
            if publish::hash_file(&body)? != component.hash {
                return Err(io::Error::other("provider rejected body checksum mismatch"));
            }
            let pending = dest.with_extension("pending");
            let mut output = File::create(&pending)?;
            io::copy(&mut File::open(body)?, &mut output)?;
            output.sync_all()?;
            drop(output);
            fs::rename(pending, &dest)?;
            sync_dir(&archive)?;
            publish::checkpoint("archived_body");
        }
        if publish::hash_file(&dest)? != component.hash {
            return Err(io::Error::other("provider quarantine checksum mismatch"));
        }
    }
    if !archived.try_exists()? {
        files::json(&archived, intent)?;
    }
    if !archive.join("reason.json").try_exists()? {
        files::json(&archive.join("reason.json"), &reason)?;
    } else {
        let previous: String = files::read_json(&archive.join("reason.json"))?;
        if previous.len() > 256 || previous.chars().any(char::is_control) {
            return Err(io::Error::other(
                "invalid archived provider rejection reason",
            ));
        }
    }
    sync_dir(&archive)?;
    publish::checkpoint("quarantine");
    acquisition::settled(root, name, &intent.manifest, "rejected")?;
    cleanup(root, name, "rejected.json")
}
