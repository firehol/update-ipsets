//! Replay only the exact journaled suffix of ingester-owned numeric ledgers.
use super::checkpoint;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::Path,
};
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Append {
    pub name: String,
    pub offset: u64,
    pub length: u64,
    pub hash: String,
}
pub(super) fn prepare(
    directory: &Path,
    apply: &Path,
    name: &str,
    header: &str,
    rows: &Path,
) -> io::Result<Append> {
    let target = directory.join(name);
    let offset = match fs::metadata(&target) {
        Ok(m) => m.len(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => 0,
        Err(e) => return Err(e),
    };
    let batch_path = apply.join(format!("{name}.batch"));
    let mut batch = File::create(&batch_path)?;
    if offset == 0 {
        batch.write_all(header.as_bytes())?;
    }
    io::copy(&mut File::open(rows)?, &mut batch)?;
    batch.sync_all()?;
    drop(batch);
    // The journal rename syncs this directory before first-seen publication.
    let (length, hash) = digest(&batch_path)?;
    Ok(Append {
        name: name.into(),
        offset,
        length,
        hash,
    })
}
pub(super) fn apply(directory: &Path, staging: &Path, append: &Append) -> io::Result<()> {
    if !matches!(
        append.name.as_str(),
        "history.csv" | "changesets.csv" | "retention.csv"
    ) {
        return Err(io::Error::other("invalid ledger journal name"));
    }
    let batch = staging.join(format!("{}.batch", append.name));
    if digest(&batch)? != (append.length, append.hash.clone()) {
        return Err(io::Error::other("ledger batch checksum mismatch"));
    }
    let target = directory.join(&append.name);
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&target)?;
    let length = file.metadata()?.len();
    let expected = append
        .offset
        .checked_add(append.length)
        .ok_or_else(|| io::Error::other("ledger length overflow"))?;
    if length < append.offset || length > expected {
        return Err(io::Error::other("ledger changed outside pending append"));
    }
    file.seek(SeekFrom::Start(append.offset))?;
    let mut input = File::open(&batch)?;
    let mut remaining = length - append.offset;
    let mut a = [0; 8192];
    let mut b = [0; 8192];
    while remaining > 0 {
        let n = remaining.min(a.len() as u64) as usize;
        file.read_exact(&mut a[..n])?;
        input.read_exact(&mut b[..n])?;
        if a[..n] != b[..n] {
            return Err(io::Error::other(
                "ledger suffix does not match pending append",
            ));
        }
        remaining -= n as u64;
    }
    if length != expected {
        // Only this update's proven matching, incomplete suffix is rewritten.
        file.set_len(append.offset)?;
        file.seek(SeekFrom::Start(append.offset))?;
        input.rewind()?;
        let mut buffer = [0; 8192];
        loop {
            let n = input.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            file.write_all(&buffer[..n])?;
            checkpoint(&format!("ledger.{}.partial", append.name));
        }
    }
    file.sync_all()?;
    // The caller syncs the directory once after all ledger files.
    checkpoint(&format!("ledger.{}", append.name));
    Ok(())
}
pub(crate) fn digest(path: &Path) -> io::Result<(u64, String)> {
    digest_with_buffer(path, &mut [0; 65536])
}
pub(super) fn digest_with_buffer(path: &Path, b: &mut [u8; 65536]) -> io::Result<(u64, String)> {
    let mut file = File::open(path)?;
    let mut h = Sha256::new();
    let mut length = 0;
    loop {
        let n = file.read(b)?;
        if n == 0 {
            break;
        }
        length += n as u64;
        h.update(&b[..n]);
    }
    Ok((length, crate::hash::hex(&h.finalize())))
}
pub(super) fn rows(path: &Path, text: &str) -> io::Result<()> {
    // Only the checksummed batch is replayed. Rows are disposable input.
    fs::write(path, text)
}
