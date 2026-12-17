//! A journaled, never-reused permit closes delayed systemd activation races.
use super::manager;
use crate::{layout, store::files};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    id: String,
}
pub(super) struct Job {
    parent: PathBuf,
    id: String,
}
fn error() -> io::Error {
    io::Error::other("artifact staging ownership is invalid")
}
pub(super) fn regular(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        _ => Err(error()),
    }
}
fn directory(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        _ => Err(error()),
    }
}
impl Job {
    pub fn unit(&self) -> String {
        format!("update-ipsets-artifact-{}.service", self.id)
    }
    pub fn description(&self) -> String {
        format!("update-ipsets artifact {}", self.id)
    }
    pub fn stage(&self) -> PathBuf {
        self.parent.join(format!("job-{}", self.id))
    }
    pub fn parent(&self) -> &Path {
        &self.parent
    }
    pub fn prepare(parent: &Path, password: &str) -> io::Result<Self> {
        validate_entries(parent, None)?;
        if regular(&parent.join("transfer.json"))?
            || regular(&parent.join("transfer.pending"))?
            || regular(&parent.join("fanout.json"))?
            || regular(&parent.join("fanout.pending"))?
        {
            return Err(io::Error::other("artifact recovery is required"));
        }
        let mut random = [0u8; 16];
        File::open("/dev/urandom")?.read_exact(&mut random)?;
        let id = crate::hash::hex(&random);
        let job = Self {
            parent: parent.to_owned(),
            id,
        };
        files::json(
            &parent.join("transfer.json"),
            &Record { id: job.id.clone() },
        )?;
        checkpoint("artifact.journal");
        fs::create_dir(job.stage())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(job.stage(), fs::Permissions::from_mode(0o700))?;
        }
        layout::sync_dir(parent)?;
        checkpoint("artifact.stage");
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut secret = options.open(job.stage().join("password"))?;
        secret.write_all(password.as_bytes())?;
        secret.write_all(b"\n")?;
        secret.sync_all()?;
        drop(secret);
        let permit = options.open(job.stage().join("permit"))?;
        permit.sync_all()?;
        drop(permit);
        layout::sync_dir(&job.stage())?;
        checkpoint("artifact.permit");
        Ok(job)
    }
    pub fn revoke(&self) -> io::Result<()> {
        if directory(&self.stage())? {
            regular(&self.stage().join("permit"))?;
            files::remove(&self.stage().join("permit"))?;
            // Also persist a previous unlink whose fsync was interrupted.
            layout::sync_dir(&self.stage())?;
        }
        Ok(())
    }
    pub fn stop(&self) -> io::Result<()> {
        self.revoke()?;
        manager::quiesce(self)?;
        checkpoint("artifact.stopped");
        Ok(())
    }
    pub fn cleanup(self) -> io::Result<()> {
        self.stop()?;
        if directory(&self.stage())? {
            fs::remove_dir_all(self.stage())?;
            layout::sync_dir(&self.parent)?;
        }
        checkpoint("artifact.cleaned");
        files::remove(&self.parent.join("transfer.json"))?;
        Ok(())
    }
}
fn validate_entries(parent: &Path, job: Option<&Job>) -> io::Result<()> {
    for entry in fs::read_dir(parent)? {
        let entry = entry?;
        if matches!(
            entry.file_name().to_str(),
            Some(
                "buildzone"
                    | "transfer.json"
                    | "transfer.pending"
                    | "fanout.json"
                    | "fanout.pending"
            )
        ) {
            regular(&entry.path())?;
        } else if job.is_some_and(|j| entry.path() == j.stage()) {
            directory(&entry.path())?;
        } else {
            return Err(io::Error::other(
                "unowned artifact staging preserved; inspection required",
            ));
        }
    }
    Ok(())
}
pub(super) fn recover(parent: &Path) -> io::Result<()> {
    if !directory(parent)? {
        return Ok(());
    }
    if !regular(&parent.join("transfer.json"))? {
        validate_entries(parent, None)?;
        files::remove(&parent.join("transfer.pending"))?;
        // A child is never dispatched until the marker rename is durable.
        files::remove(&parent.join("fanout.pending"))?;
        return Ok(());
    }
    let mut data = Vec::new();
    File::open(parent.join("transfer.json"))?
        .take(1025)
        .read_to_end(&mut data)?;
    if data.len() > 1024 {
        return Err(error());
    }
    let record: Record = serde_json::from_slice(&data).map_err(|_| error())?;
    if record.id.len() != 32
        || !record
            .id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(error());
    }
    let job = Job {
        parent: parent.to_owned(),
        id: record.id,
    };
    validate_entries(parent, Some(&job))?;
    job.cleanup()?;
    files::remove(&parent.join("transfer.pending"))
}
fn checkpoint(_point: &str) {
    #[cfg(test)]
    if std::env::var("INGESTER_ARTIFACT_CRASH").as_deref() == Ok(_point) {
        std::process::exit(86);
    }
}
pub(super) fn started() {
    checkpoint("artifact.started");
}
pub(super) fn promoted() {
    checkpoint("artifact.promoted");
}
