//! Sole unsafe boundary: a private file remains immutable for the mapped reader.
use crate::{
    layout::{directory, sync_dir, Root},
    provider::{Family, MAX_RECORD},
};
use iprange_livedb::{CancellationToken, FeedName};
use serde::Deserialize;
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    net::IpAddr,
    sync::atomic::{AtomicU64, Ordering},
};

#[derive(Deserialize)]
struct Asn<'a> {
    #[serde(default)]
    autonomous_system_number: u32,
    #[serde(default, borrow)]
    autonomous_system_organization: &'a str,
}

/// Copies decoded bytes into an exclusively owned file; no mapped references escape.
pub(super) fn scan(
    root: &mut Root,
    provider: FeedName,
    mut input: impl Read,
    remaining_decoded: &mut u64,
    cancellation: &CancellationToken,
    mut emit: impl FnMut(Family, u128, u128, u32, &str) -> io::Result<()>,
) -> io::Result<u64> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let work = directory(&root.path().join("spool"), "work")?;
    let providers = directory(&work, "providers")?;
    let private = directory(&providers, provider.as_str())?;
    let path = private.join(format!(
        "mmdb-{}-{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    let result = (|| {
        let mut buffer = [0; 64 * 1024];
        loop {
            cancelled(cancellation)?;
            let n = input.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            *remaining_decoded = remaining_decoded
                .checked_sub(n as u64)
                .ok_or_else(|| crate::extract::invalid_body("provider decoded-byte limit"))?;
            file.write_all(&buffer[..n])?;
        }
        file.sync_all()?;
        // No writable handle remains before mapping, including on decoding errors.
        drop(file);
        // SAFETY: create_new established ownership under the retained exclusive root
        // lock. This scope never modifies/truncates the file; the reader cannot escape
        // and is dropped before cleanup. Other processes must respect the private
        // ingester namespace. No shared/upstream pathname is mapped.
        let reader = unsafe { maxminddb::Reader::open_mmap(&path) }.map_err(decode_error)?;
        preflight(&reader, cancellation, 16_000_000)?;
        let mut count = 0u64;
        for result in reader
            .networks(maxminddb::WithinOptions::default().include_networks_without_data())
            .map_err(decode_error)?
        {
            cancelled(cancellation)?;
            let result = result.map_err(decode_error)?;
            let network = result.network().map_err(decode_error)?;
            let Some(record) = result.decode::<Asn<'_>>().map_err(decode_error)? else {
                continue;
            };
            if record.autonomous_system_organization.len() > MAX_RECORD {
                return Err(crate::extract::invalid_body(
                    "provider organization exceeds record limit",
                ));
            }
            let (family, from, to) = match (network.network(), network.broadcast()) {
                (IpAddr::V4(from), IpAddr::V4(to)) => {
                    (Family::Ipv4, u32::from(from) as u128, u32::from(to) as u128)
                }
                (IpAddr::V6(from), IpAddr::V6(to)) => {
                    (Family::Ipv6, u128::from(from), u128::from(to))
                }
                _ => return Err(crate::extract::invalid_body("MMDB mixed address family")),
            };
            emit(
                family,
                from,
                to,
                record.autonomous_system_number,
                record.autonomous_system_organization,
            )?;
            count += 1;
        }
        Ok(count)
    })();
    // The closure has dropped the mapping and every file handle on all return paths.
    fs::remove_file(&path)?;
    sync_dir(&private)?;
    result
}
// Including aliases and empty leaves exposes every terminal to the work counter.
fn preflight<S: AsRef<[u8]>>(
    reader: &maxminddb::Reader<S>,
    token: &CancellationToken,
    max_visits: u64,
) -> io::Result<u64> {
    cancelled(token)?;
    let options = maxminddb::WithinOptions::default()
        .include_networks_without_data()
        .include_aliased_networks();
    let mut count = 0;
    for result in reader.networks(options).map_err(decode_error)? {
        cancelled(token)?;
        result.map_err(decode_error)?;
        if count == max_visits {
            return Err(crate::extract::invalid_body(
                "provider MMDB traversal limit",
            ));
        }
        count += 1;
    }
    Ok(count)
}
fn decode_error(error: maxminddb::MaxMindDbError) -> io::Error {
    match error {
        maxminddb::MaxMindDbError::Io(e) | maxminddb::MaxMindDbError::Mmap(e) => e,
        _ => crate::extract::invalid_body("invalid provider MMDB"),
    }
}
fn cancelled(token: &CancellationToken) -> io::Result<()> {
    if token.is_cancelled() {
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "provider import cancelled",
        ))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests;

/// Called only for this provider's durable application journal under the root lock.
pub(super) fn clear_owned(root: &Root, provider: FeedName) -> io::Result<()> {
    let path = root
        .path()
        .join("spool/work/providers")
        .join(provider.as_str());
    if !path.try_exists()? {
        return Ok(());
    }
    let entries = fs::read_dir(&path)?.collect::<io::Result<Vec<_>>>()?;
    for entry in &entries {
        let name = entry.file_name();
        let valid = name.to_str().and_then(|s| s.strip_prefix("mmdb-")).and_then(|s| s.strip_suffix(".tmp")).is_some_and(|s| {
            let mut fields = s.split('-');
            matches!((fields.next(), fields.next(), fields.next()), (Some(a),Some(b),None) if !a.is_empty() && !b.is_empty() && a.bytes().chain(b.bytes()).all(|b|b.is_ascii_digit()))
        });
        if !valid || !entry.file_type()?.is_file() {
            return Err(io::Error::other("unowned provider MMDB staging"));
        }
    }
    for entry in entries {
        fs::remove_file(entry.path())?;
    }
    sync_dir(&path)
}

#[cfg(test)]
pub(super) fn fixture(ipv6: bool) -> Vec<u8> {
    tests::database(ipv6)
}
