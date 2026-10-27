use crate::layout::sync_dir;
use serde::{de::DeserializeOwned, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::Path,
};
pub(crate) fn read_json<T: DeserializeOwned>(path: &Path) -> io::Result<T> {
    serde_json::from_reader(File::open(path)?).map_err(io::Error::other)
}
pub(crate) fn json(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let bytes = serde_json::to_vec(value).map_err(io::Error::other)?;
    atomic(path, &bytes)
}
pub(crate) fn atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension("pending");
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    if path.file_name().is_some_and(|name| name == "intent.json") {
        super::checkpoint("intent.pending");
    }
    drop(file);
    fs::rename(&tmp, path)?;
    sync_dir(
        path.parent()
            .ok_or_else(|| io::Error::other("missing parent"))?,
    )
}
pub(crate) fn dir(parent: &Path, name: &str) -> io::Result<std::path::PathBuf> {
    crate::layout::directory(parent, name)
}
pub(crate) fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => sync_dir(
            path.parent()
                .ok_or_else(|| io::Error::other("missing parent"))?,
        ),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}
