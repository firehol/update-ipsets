//! One manifest selects a complete immutable provider generation.
use super::{
    build, decode,
    records::{Label, Records},
    Family, Input,
};
use crate::{
    layout::{directory, sync_dir, Root},
    store::{files, sdk},
};
use iprange_livedb::{CancellationToken, FeedName, ImmutableReader};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    time::{Duration, UNIX_EPOCH},
};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Component {
    pub input: Input,
    pub hash: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Manifest {
    pub schema: u32,
    pub provider: String,
    pub generation: String,
    pub settings_hash: String,
    pub stamp: u32,
    pub kind: String,
    pub inputs: Vec<Component>,
    pub ipv4: bool,
    pub ipv6: bool,
}
#[derive(Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Intent {
    pub(super) manifest: Manifest,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) previous: Option<Manifest>,
}
#[derive(Serialize, Deserialize, PartialEq, Eq)]
pub struct Metadata {
    pub manifest: Manifest,
    pub family: Family,
    pub labels: Vec<Label>,
}

pub struct Reader {
    pub manifest: Manifest,
    pub ipv4: Option<ImmutableReader>,
    pub ipv6: Option<ImmutableReader>,
}
pub(super) fn base(root: &Root, name: FeedName) -> PathBuf {
    root.path().join("state/providers").join(name.as_str())
}
pub fn current(root: &Root, name: FeedName) -> io::Result<Option<Manifest>> {
    let path = base(root, name).join("current.json");
    if !path.try_exists()? {
        return Ok(None);
    }
    let m: Manifest = files::read_json(&path)?;
    valid_manifest(name, &m)?;
    Ok(Some(m))
}
pub(super) fn valid_manifest(name: FeedName, m: &Manifest) -> io::Result<()> {
    if !matches!(m.schema, 1 | 2)
        || !digest_name(&m.settings_hash)
        || !matches!(m.kind.as_str(), "asn" | "geoip")
        || m.inputs.is_empty()
        || m.inputs.len() > 2
        || m.ipv4 != m.inputs.iter().any(|c| c.input.family != Family::Ipv6)
        || m.ipv6 != m.inputs.iter().any(|c| c.input.family != Family::Ipv4)
        || m.provider != name.as_str()
        || m.generation.len() != 64
        || !m
            .generation
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err(io::Error::other("invalid provider manifest identity"));
    }
    if m.inputs.iter().any(|c| {
        c.hash.len() != 64
            || !c
                .hash
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    }) {
        return Err(io::Error::other("invalid provider component hash"));
    }
    super::validate(&crate::catalog::Source {
        roles: vec![m.kind.clone()],
        provider_inputs: m.inputs.iter().map(|c| c.input.clone()).collect(),
        ..Default::default()
    })?;
    let identity = serde_json::to_vec(&(m.schema, &m.kind, &m.settings_hash, &m.inputs, m.stamp))
        .map_err(io::Error::other)?;
    if crate::hash::hex(&Sha256::digest(identity)) != m.generation {
        return Err(io::Error::other("provider generation digest mismatch"));
    }
    Ok(())
}
pub fn open(root: &Root, name: FeedName) -> io::Result<Option<Reader>> {
    let Some(m) = current(root, name)? else {
        return Ok(None);
    };
    let dir = base(root, name).join("generations").join(&m.generation);
    let ipv4 = if m.ipv4 {
        Some(open_family(&dir.join("ipv4.v4"), &m, Family::Ipv4)?)
    } else {
        None
    };
    let ipv6 = if m.ipv6 {
        Some(open_family(&dir.join("ipv6.v4"), &m, Family::Ipv6)?)
    } else {
        None
    };
    Ok(Some(Reader {
        manifest: m,
        ipv4,
        ipv6,
    }))
}
pub(super) fn open_family(
    path: &Path,
    m: &Manifest,
    family: Family,
) -> io::Result<ImmutableReader> {
    open_with_metadata(path, m, family).map(|(reader, _)| reader)
}
pub(super) fn open_with_metadata(
    path: &Path,
    m: &Manifest,
    family: Family,
) -> io::Result<(ImmutableReader, Metadata)> {
    let reader = sdk::check(ImmutableReader::open(path))?;
    super::verify::header(&reader, m, family)?;
    if reader
        .metadata_json_len()
        .is_none_or(|len| len > 20 * 1024 * 1024)
    {
        return Err(io::Error::other("provider metadata missing or oversized"));
    }
    let metadata = sdk::check(reader.metadata_json())?
        .ok_or_else(|| io::Error::other("provider dictionary missing"))?;
    let metadata: Metadata = serde_json::from_slice(&metadata).map_err(io::Error::other)?;
    if metadata.manifest != *m || metadata.family != family {
        return Err(io::Error::other("provider generation/dictionary mismatch"));
    }
    super::verify::dictionary(&reader, m, &metadata.labels)?;
    Ok((reader, metadata))
}
pub(super) fn hash_file(path: &Path) -> io::Result<String> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.len() > crate::fetch::MAX_BODY_BYTES {
        return Err(io::Error::other("invalid provider component file"));
    }
    let mut file = File::open(path)?;
    let mut hash = Sha256::new();
    let mut bytes = [0; 65536];
    loop {
        let n = file.read(&mut bytes)?;
        if n == 0 {
            break;
        }
        hash.update(&bytes[..n]);
    }
    Ok(crate::hash::hex(&hash.finalize()))
}
/// Bodies must reside in this provider's accepted component namespace.
pub(super) fn publish(
    root: &mut Root,
    name: FeedName,
    kind: &str,
    inputs: Vec<Input>,
    bodies: &[PathBuf],
    stamp: u32,
) -> io::Result<Manifest> {
    let state = directory(root.path(), "state")?;
    let providers = directory(&state, "providers")?;
    let dir = directory(&providers, name.as_str())?;
    let apply = directory(&dir, "apply")?;
    if inputs.len() != bodies.len() {
        return Err(io::Error::other("provider component count mismatch"));
    }
    if apply.join("intent.json").try_exists()?
        || apply.join("rejected.json").try_exists()?
        || apply.join("done.json").try_exists()?
    {
        return Err(io::Error::other("provider application requires recovery"));
    }
    let settings_hash = super::acquisition::settings_hash(root, name, kind, &inputs)?;
    let mut components = Vec::new();
    for (input, path) in inputs.into_iter().zip(bodies) {
        components.push(Component {
            input,
            hash: hash_file(path)?,
        });
    }
    let previous = current(root, name)?.filter(|m| m.schema == 2);
    if let Some(old) = &previous {
        if old.kind == kind && old.settings_hash == settings_hash && old.inputs == components {
            let _ =
                open(root, name)?.ok_or_else(|| io::Error::other("provider selection missing"))?;
            super::bundle::refresh(root, name, old, bodies)?;
            return Ok(old.clone());
        }
    }
    let identity = serde_json::to_vec(&(2u32, kind, &settings_hash, &components, stamp))
        .map_err(io::Error::other)?;
    let generation = crate::hash::hex(&Sha256::digest(identity));
    let m = Manifest {
        schema: 2,
        provider: name.as_str().into(),
        generation,
        settings_hash,
        stamp,
        kind: kind.into(),
        ipv4: components.iter().any(|c| c.input.family != Family::Ipv6),
        ipv6: components.iter().any(|c| c.input.family != Family::Ipv4),
        inputs: components,
    };
    let generations = directory(&dir, "generations")?;
    let candidate = generations.join(&m.generation);
    if candidate.try_exists()? {
        // A provider can repeat a rejected body with a fixed Last-Modified.
        // Only a matching evidence archive permits retrying that candidate.
        super::recovery::check_settlement(root, name, &m)?;
        super::recovery::entries(&candidate, &["ipv4.v4", "ipv6.v4"], &[])?;
    }
    let intent = Intent {
        manifest: m,
        previous,
    };
    valid_manifest(name, &intent.manifest)?;
    super::recovery::require_idle(root, name)?;
    files::json(&apply.join("intent.json"), &intent)?;
    checkpoint("intent");
    match apply_intent(root, name, &intent, bodies) {
        Err(error) => {
            if let Some(reason) = crate::extract::input_failure(&error) {
                super::recovery::reject(root, name, &intent, Some(reason))?;
            }
            Err(error)
        }
        result => result,
    }
}
pub(super) fn apply_intent(
    root: &mut Root,
    name: FeedName,
    intent: &Intent,
    bodies: &[PathBuf],
) -> io::Result<Manifest> {
    let m = &intent.manifest;
    valid_manifest(name, m)?;
    let selected = current(root, name)?;
    if let Some(old) = selected.as_ref().filter(|old| old.schema == 2 && *old != m) {
        super::bundle::verify(root, name, old)?;
        let _ = open(root, name)?.ok_or_else(|| io::Error::other("provider selection missing"))?;
    }
    if m.schema == 2
        && selected.as_ref() != Some(m)
        && selected.as_ref().filter(|old| old.schema == 2) != intent.previous.as_ref()
    {
        return Err(io::Error::other("provider predecessor mismatch"));
    }
    if selected.is_some_and(|old| old != *m && old.stamp >= m.stamp) {
        return Err(io::Error::other(
            "provider intent would roll back selected generation",
        ));
    }
    if bodies.len() != m.inputs.len() {
        return Err(io::Error::other("provider component count mismatch"));
    }
    for (path, input) in bodies.iter().zip(&m.inputs) {
        if hash_file(path)? != input.hash {
            return Err(io::Error::other("provider accepted body hash mismatch"));
        }
    }
    let dir = base(root, name);
    let generations = directory(&dir, "generations")?;
    let generation = directory(&generations, &m.generation)?;
    reserve_capacity(&generations, &generation, m, bodies)?;
    let work_parent = directory(&root.path().join("spool"), "provider-work")?;
    let work = directory(&work_parent, name.as_str())?;
    clear_work(&work)?;
    super::mmdb::clear_owned(root, name)?;
    let cancel = CancellationToken::new();
    let mut records = Records::create_with_cancel(&work, &cancel)?;
    for path in bodies {
        records.charge(fs::metadata(path)?.len())?;
    }
    let decoded = decode::Decoded::new();
    for (component, path) in m.inputs.iter().zip(bodies) {
        decode::component(
            root,
            name,
            &component.input,
            path,
            &mut records,
            &decoded,
            &cancel,
        )?;
    }
    records.finish()?;
    checkpoint("decoded");
    records.release_index();
    let mut labels = records.labels.clone();
    labels.sort();
    let ids = records
        .labels
        .iter()
        .map(|label| labels.binary_search(label).unwrap() as u32)
        .collect::<Vec<_>>();
    let names = (0..if m.kind == "geoip" { labels.len() } else { 0 })
        .map(|i| FeedName::new(&format!("label{i}")).map_err(io::Error::other))
        .collect::<io::Result<Vec<_>>>()?;
    for (family, present, file) in [
        (Family::Ipv4, m.ipv4, "ipv4.v4"),
        (Family::Ipv6, m.ipv6, "ipv6.v4"),
    ] {
        if !present {
            continue;
        }
        let path = generation.join(file);
        if path.try_exists()? {
            super::verify::candidate(&path, m, family, &labels, &cancel)?;
            stamp_file(&path, m.stamp)?;
            continue;
        }
        let metadata = metadata_bytes(&Metadata {
            manifest: m.clone(),
            family,
            labels: labels.clone(),
        })?;
        let formats = m
            .inputs
            .iter()
            .filter(|c| c.input.family == family || c.input.family == Family::Both)
            .map(|c| c.input.format.as_str())
            .collect::<Vec<_>>();
        build::family(
            &mut records,
            &work,
            &path,
            family,
            &m.kind,
            formats.contains(&"caida_prefix2as"),
            formats.contains(&"iptoasn_combined_tsv"),
            &metadata,
            &ids,
            &names,
        )?;
        stamp_file(&path, m.stamp)?;
        super::verify::candidate(&path, m, family, &labels, &cancel)?;
        checkpoint(file);
    }
    super::bundle::retain(root, name, intent, bodies)?;
    sync_dir(&generation)?;
    checkpoint("generation");
    files::json(&dir.join("current.json"), m)?;
    checkpoint("manifest");
    files::json(&dir.join("apply/done.json"), m)?;
    drop(records);
    clear_work(&work)?;
    Ok(m.clone())
}
pub(super) fn digest_name(name: &str) -> bool {
    name.len() == 64
        && name
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn reserve_capacity(
    generations: &Path,
    generation: &Path,
    m: &Manifest,
    bodies: &[PathBuf],
) -> io::Result<()> {
    const GIB: u64 = 1024 * 1024 * 1024;
    sdk::recover_provider_generation(generation, m.ipv4, m.ipv6)?;
    let mut reserve = 0;
    for (file, supplied) in [("ipv4.v4", m.ipv4), ("ipv6.v4", m.ipv6)] {
        let path = generation.join(file);
        if supplied {
            if !path.try_exists()? {
                reserve += GIB;
            }
        } else if path.try_exists()? {
            return Err(io::Error::other("unexpected provider family candidate"));
        }
    }
    // Completed candidates already count below. Only one SDK workspace is active.
    let mut used = reserve + if reserve == 0 { 0 } else { GIB };
    if m.schema == 2 {
        // Count the larger of in-progress and final raw sizes once.
        used += 64 * 1024;
        for body in bodies {
            used += fs::metadata(body)?.len();
        }
    }
    for entry in fs::read_dir(generations)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() || !entry.file_name().to_str().is_some_and(digest_name) {
            return Err(io::Error::other("unexpected provider generation entry"));
        }
        for file in fs::read_dir(entry.path())? {
            let file = file?;
            if !file.file_type()?.is_file()
                || !matches!(
                    file.file_name().to_str(),
                    Some(
                        "ipv4.v4"
                            | "ipv6.v4"
                            | "component0"
                            | "component1"
                            | "receipts.json"
                            | "component0.pending"
                            | "component1.pending"
                            | "receipts.pending"
                    )
                )
            {
                return Err(io::Error::other("unexpected provider generation file"));
            }
            if entry.path() != generation
                || m.schema != 2
                || matches!(file.file_name().to_str(), Some("ipv4.v4" | "ipv6.v4"))
            {
                used = used.saturating_add(file.metadata()?.len());
            }
        }
    }
    if used > 16 * GIB {
        return Err(super::invalid("provider retained-generation limit"));
    }
    Ok(())
}
pub(super) fn clear_work(work: &Path) -> io::Result<()> {
    if !fs::symlink_metadata(work)?.is_dir() {
        return Err(io::Error::other("invalid provider workspace"));
    }
    for entry in fs::read_dir(work)? {
        let entry = entry?;
        let name = entry.file_name();
        let serial = name
            .to_str()
            .and_then(|n| n.strip_prefix("sort-"))
            .and_then(|n| n.strip_suffix(".bin"));
        if !entry.file_type()?.is_file()
            || !(name == "ranges.bin"
                || serial.is_some_and(|s| s.parse::<usize>().is_ok_and(|n| n.to_string() == s)))
        {
            return Err(io::Error::other("unowned provider work entry"));
        }
    }
    for entry in fs::read_dir(work)? {
        fs::remove_file(entry?.path())?;
    }
    sync_dir(work)
}
#[cfg(not(test))]
pub(super) fn checkpoint(_: &str) {}
#[cfg(test)]
pub(super) fn checkpoint(point: &str) {
    if std::env::var("INGESTER_PROVIDER_CRASH").ok().as_deref() == Some(point) {
        std::process::exit(86)
    }
}

fn stamp_file(path: &Path, stamp: u32) -> io::Result<()> {
    let file = File::open(path)?;
    file.set_times(
        fs::FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(u64::from(stamp))),
    )?;
    file.sync_all()
}

fn metadata_bytes(metadata: &Metadata) -> io::Result<Vec<u8>> {
    struct Bounded(Vec<u8>);
    impl io::Write for Bounded {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if bytes.len() > 20 * 1024 * 1024 - self.0.len() {
                return Err(super::invalid("provider metadata limit"));
            }
            self.0.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut output = Bounded(Vec::new());
    serde_json::to_writer(&mut output, metadata)
        .map_err(|_| super::invalid("provider metadata limit"))?;
    Ok(output.0)
}
