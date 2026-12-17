//! Schema 2 keeps the checked download and mapping under one selection.
//! Only the predecessor recorded by the publishing transaction can be retired.
use super::{
    publish::{self, Intent},
    recovery::entries,
    Family, Manifest,
};
use crate::{
    fetch::Receipt,
    layout::{sync_dir, Root},
    store::files,
};
use iprange_livedb::FeedName;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Bundle {
    generation: String,
    requests: Vec<String>,
    receipts: Vec<Receipt>,
    ranges: u64,
    min_ranges: u64,
    max_ranges: u64,
    started_at: u32,
}

fn path(root: &Root, name: FeedName, m: &Manifest) -> PathBuf {
    publish::base(root, name)
        .join("generations")
        .join(&m.generation)
}
fn names(m: &Manifest) -> Vec<&'static str> {
    let mut list = vec!["receipts.json", "component0"];
    if m.inputs.len() == 2 {
        list.push("component1");
    }
    if m.ipv4 {
        list.push("ipv4.v4");
    }
    if m.ipv6 {
        list.push("ipv6.v4");
    }
    list
}
fn read(dir: &Path, m: &Manifest) -> io::Result<Bundle> {
    let mut allowed = names(m);
    // An equal-body validator replacement may have lost its final rename.
    allowed.push("receipts.pending");
    entries(dir, &allowed, &[])?;
    let b: Bundle = files::read_json(&dir.join("receipts.json"))?;
    if b.generation != m.generation
        || b.receipts.len() != m.inputs.len()
        || !b.requests.is_empty()
            && (b.requests.len() != b.receipts.len()
                || !b.requests.iter().all(|s| publish::digest_name(s)))
        || b.receipts
            .iter()
            .zip(&m.inputs)
            .any(|(r, c)| r.hash != c.hash)
        || b.ranges < b.min_ranges
        || b.ranges > b.max_ranges
        || b.started_at > m.stamp
    {
        return Err(io::Error::other("invalid provider bundle metadata"));
    }
    Ok(b)
}
pub(super) fn stats(root: &Root, name: FeedName, m: &Manifest) -> io::Result<serde_json::Value> {
    if m.schema == 1 {
        return Ok(serde_json::Value::Null);
    }
    let b = read(&path(root, name, m), m)?;
    Ok(
        serde_json::json!({"ranges":b.ranges,"min_ranges":b.min_ranges,"max_ranges":b.max_ranges,
        "started_at":b.started_at,"last_checked":b.receipts.iter().map(|r|r.fetched_at).max()}),
    )
}
pub(super) fn validator(
    root: &Root,
    name: FeedName,
    m: &Manifest,
    i: usize,
    request: &str,
) -> io::Result<Option<(PathBuf, u64)>> {
    if m.schema == 1 {
        return Ok(None);
    }
    let dir = path(root, name, m);
    let b = read(&dir, m)?;
    if b.requests.get(i).map(String::as_str) != Some(request) {
        return Ok(None);
    }
    let Some(modified) = b.receipts[i].last_modified else {
        return Ok(None);
    };
    let body = dir.join(format!("component{i}"));
    if publish::hash_file(&body)? != m.inputs[i].hash {
        return Err(io::Error::other("retained provider checksum mismatch"));
    }
    Ok(Some((body, modified)))
}

fn collect(
    root: &Root,
    name: FeedName,
    m: &Manifest,
    bodies: &[PathBuf],
) -> io::Result<(Vec<String>, Vec<Receipt>)> {
    let requests = super::acquisition::requests(root, name, m)?;
    let mut receipts = Vec::new();
    for (body, c) in bodies.iter().zip(&m.inputs) {
        let r: Receipt = files::read_json(&body.with_file_name("receipt.json"))?;
        if r.hash != c.hash {
            return Err(io::Error::other("provider receipt mismatch"));
        }
        receipts.push(r);
    }
    Ok((requests, receipts))
}

pub(super) fn refresh(
    root: &Root,
    name: FeedName,
    m: &Manifest,
    bodies: &[PathBuf],
) -> io::Result<()> {
    let dir = path(root, name, m);
    let mut b = read(&dir, m)?;
    verify(root, name, m)?;
    (b.requests, b.receipts) = collect(root, name, m, bodies)?;
    files::json(&dir.join("receipts.json"), &b)
}

pub(super) fn retain(
    root: &Root,
    name: FeedName,
    intent: &Intent,
    bodies: &[PathBuf],
) -> io::Result<()> {
    let m = &intent.manifest;
    if m.schema == 1 {
        return Ok(());
    }
    let dir = path(root, name, m);
    let (requests, receipts) = collect(root, name, m, bodies)?;
    let previous = intent
        .previous
        .as_ref()
        .map(|old| read(&path(root, name, old), old))
        .transpose()?;
    let mut ranges = 0;
    for (present, file, family) in [
        (m.ipv4, "ipv4.v4", Family::Ipv4),
        (m.ipv6, "ipv6.v4", Family::Ipv6),
    ] {
        if present {
            ranges += publish::open_family(&dir.join(file), m, family)?
                .info()
                .range_record_count;
        }
    }
    let b = Bundle {
        generation: m.generation.clone(),
        requests,
        receipts,
        ranges,
        min_ranges: previous
            .as_ref()
            .map_or(ranges, |p| p.min_ranges.min(ranges)),
        max_ranges: previous
            .as_ref()
            .map_or(ranges, |p| p.max_ranges.max(ranges)),
        started_at: previous.as_ref().map_or(m.stamp, |p| p.started_at),
    };
    for (i, body) in bodies.iter().enumerate() {
        let dest = dir.join(format!("component{i}"));
        if !dest.try_exists()? {
            let tmp = dest.with_extension("pending");
            let mut out = File::create(&tmp)?;
            io::copy(&mut File::open(body)?, &mut out)?;
            out.sync_all()?;
            fs::rename(tmp, &dest)?;
            publish::checkpoint("raw");
        }
    }
    files::json(&dir.join("receipts.json"), &b)?;
    verify(root, name, m)
}
pub(super) fn verify(root: &Root, name: FeedName, m: &Manifest) -> io::Result<()> {
    if m.schema == 1 {
        return Ok(());
    }
    let dir = path(root, name, m);
    read(&dir, m)?;
    for (i, c) in m.inputs.iter().enumerate() {
        if publish::hash_file(&dir.join(format!("component{i}")))? != c.hash {
            return Err(io::Error::other("retained provider checksum mismatch"));
        }
    }
    Ok(())
}

pub(super) fn retire(root: &Root, name: FeedName, intent: &Intent) -> io::Result<()> {
    let Some(old) = &intent.previous else {
        return Ok(());
    };
    publish::valid_manifest(name, old)?;
    let new = &intent.manifest;
    if old.schema != 2
        || new.schema != 2
        || old.stamp >= new.stamp
        || publish::current(root, name)?.as_ref() != Some(new)
    {
        return Err(io::Error::other("invalid superseded provider identity"));
    }
    let dir = path(root, name, old);
    let parent = dir.parent().unwrap();
    let mut allowed = names(old);
    allowed.push("receipts.pending");
    entries(&dir, &allowed, &[])?;
    if dir.try_exists()? {
        // Keep ownership evidence until every payload has been withdrawn.
        if dir.join("receipts.json").try_exists()? {
            read(&dir, old)?;
            for (file, family) in [("ipv4.v4", Family::Ipv4), ("ipv6.v4", Family::Ipv6)] {
                if dir.join(file).try_exists()? {
                    publish::open_family(&dir.join(file), old, family)?;
                }
            }
            for (i, c) in old.inputs.iter().enumerate() {
                let file = dir.join(format!("component{i}"));
                if file.try_exists()? && publish::hash_file(&file)? != c.hash {
                    return Err(io::Error::other("superseded provider checksum mismatch"));
                }
            }
            for file in &allowed[1..] {
                files::remove(&dir.join(file))?;
                publish::checkpoint("retiring");
            }
            files::remove(&dir.join("receipts.json"))?;
        }
        fs::remove_dir(&dir)?;
    }
    sync_dir(parent)
}
