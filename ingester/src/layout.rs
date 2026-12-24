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
    lock: File,
}
impl Root {
    /// The supplied root must already exist. Does not remove old staging.
    pub fn open(path: &Path) -> io::Result<Self> {
        for legacy in ["state", "lib", "data/.cache.json"] {
            if path.join(legacy).try_exists()? {
                return Err(io::Error::other(
                    "legacy root requires a fresh history import",
                ));
            }
        }
        if path.join("import.incomplete").try_exists()? {
            return Err(io::Error::other("incomplete history import"));
        }
        let root = Self::open_locked(path, directory)?;
        if root.path.join("import.incomplete").try_exists()? {
            return Err(io::Error::other("incomplete history import"));
        }
        Ok(root)
    }
    pub(crate) fn open_import(path: &Path) -> io::Result<Self> {
        // Only a new private tree may defer directory syncs until completion.
        Self::open_locked(path, |parent, name| {
            let path = parent.join(name);
            fs::create_dir(&path)?;
            Ok(path)
        })
    }
    fn open_locked(
        path: &Path,
        make_dir: fn(&Path, &str) -> io::Result<PathBuf>,
    ) -> io::Result<Self> {
        if !fs::symlink_metadata(path)?.file_type().is_dir() {
            return Err(io::Error::other("ingester root must be a directory"));
        }
        let path = path.canonicalize()?;
        make_dir(&path, "run")?;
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
        let spool = make_dir(&path, "spool")?;
        make_dir(&spool, "fetch")?;
        make_dir(&spool, "inbox")?;
        Ok(Self { path, lock })
    }
    pub(crate) fn finish_import(self) -> io::Result<()> {
        // Temporary descriptor copies must not delay the handoff to a new owner.
        self.lock.unlock()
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

#[cfg(test)]
#[test]
fn import_handoff_releases_the_lock_even_with_a_duplicate_handle() {
    let dir = std::env::temp_dir().join(format!("handoff-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let root = Root::open_import(&dir).unwrap();
    let duplicate = root.lock.try_clone().unwrap();
    assert!(Root::open(&dir).is_err());
    root.finish_import().unwrap();
    let owner = Root::open(&dir).unwrap();
    drop(duplicate);
    assert!(Root::open(&dir).is_err());
    drop(owner);
    fs::remove_dir_all(dir).unwrap();
}
