//! Exclusive ownership of an ingester root and durable directory creation.
use std::{
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
};

/// Keep this handle alive while accessing staging or authoritative state.
/// The root must be an ingester-owned directory, never a legacy data root.
#[derive(Debug)]
pub struct Root {
    path: PathBuf,
    _lock: File,
}
impl Root {
    /// The supplied root must already exist. Does not remove old staging.
    pub fn open(path: &Path) -> io::Result<Self> {
        if !fs::symlink_metadata(path)?.file_type().is_dir() {
            return Err(io::Error::other("ingester root must be a directory"));
        }
        let path = path.canonicalize()?;
        directory(&path, "run")?;
        let lock_path = path.join("run/ingester.lock");
        match fs::symlink_metadata(&lock_path) {
            Ok(meta) if !meta.file_type().is_file() => {
                return Err(io::Error::other("invalid lock file"))
            }
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path)?;
        lock.try_lock().map_err(io::Error::other)?;
        sync_dir(&path.join("run"))?;
        let spool = directory(&path, "spool")?;
        directory(&spool, "fetch")?;
        directory(&spool, "inbox")?;
        Ok(Self { path, _lock: lock })
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
}
pub(crate) fn directory(parent: &Path, name: &str) -> io::Result<PathBuf> {
    let path = parent.join(name);
    match fs::create_dir(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            if !fs::symlink_metadata(&path)?.file_type().is_dir() {
                return Err(io::Error::other("ingester path is not a directory"));
            }
        }
        Err(e) => return Err(e),
    }
    // A previous initialization may have failed before its parent fsync.
    sync_dir(&path)?;
    sync_dir(parent)?;
    Ok(path)
}
pub(crate) fn sync_dir(path: &Path) -> io::Result<()> {
    File::open(path)?.sync_all()
}
