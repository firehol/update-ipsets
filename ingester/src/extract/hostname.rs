//! Explicit hostname extraction preserves input order and bounds in-flight work.
use super::{document::emit, lines::trim};
use std::{
    io,
    net::{IpAddr, ToSocketAddrs},
    thread,
};
pub(super) fn resolve(input: &[u8], workers: usize, hosts_file: bool) -> io::Result<Vec<u8>> {
    let input = input.strip_prefix(b"\xef\xbb\xbf").unwrap_or(input);
    let mut pending = Vec::with_capacity(256);
    let mut output = Vec::new();
    for line in input.split(|b| matches!(b, b'\r' | b'\n')) {
        if hosts_file {
            let line = line.split(|&b| b == b'#').next().unwrap_or_default();
            for value in super::lines::fields(line).skip(1) {
                pending.push(value);
                if pending.len() == 256 {
                    batch(&pending, workers, &mut output)?;
                    pending.clear();
                }
            }
        } else {
            let value = trim(line);
            if value.is_empty() {
                continue;
            }
            pending.push(value);
            if pending.len() == 256 {
                batch(&pending, workers, &mut output)?;
                pending.clear();
            }
        }
    }
    batch(&pending, workers, &mut output)?;
    Ok(output)
}
fn batch(pending: &[&[u8]], workers: usize, out: &mut Vec<u8>) -> io::Result<()> {
    let count = workers.min(pending.len());
    if count == 0 {
        return Ok(());
    }
    let results = thread::scope(|scope| -> io::Result<Vec<_>> {
        let mut handles = Vec::new();
        for worker in 0..count {
            handles.push(thread::Builder::new().spawn_scoped(
                scope,
                move || -> io::Result<Vec<_>> {
                    let mut results = Vec::new();
                    for index in (worker..pending.len()).step_by(count) {
                        let value = pending[index];
                        let mut result = Vec::new();
                        let text = std::str::from_utf8(value).ok();
                        if value.contains(&b'/')
                            || value.contains(&b'-')
                            || text.is_some_and(|v| v.parse::<IpAddr>().is_ok())
                        {
                            emit(&mut result, value)?;
                        } else if let Some(text) = text {
                            if let Ok(addresses) = (text, 0).to_socket_addrs() {
                                for address in addresses {
                                    if let IpAddr::V4(ip) = address.ip() {
                                        emit(&mut result, ip.to_string().as_bytes())?;
                                    }
                                }
                            }
                        }
                        results.push((index, result));
                    }
                    Ok(results)
                },
            )?);
        }
        let mut results = Vec::new();
        for handle in handles {
            results.extend(
                handle
                    .join()
                    .map_err(|_| io::Error::other("hostname worker failed"))??,
            );
        }
        Ok(results)
    })?;
    let mut results = results;
    results.sort_unstable_by_key(|(index, _)| *index);
    for (_, bytes) in results {
        for value in bytes.split(|&b| b == b'\n') {
            emit(out, value)?;
        }
    }
    Ok(())
}
