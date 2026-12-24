//! A descriptor selects immutable files and bounds each append-only ledger.
use super::*;
use std::io::{Read, Take};

const LEDGERS: [&str; 3] = ["history.csv", "changesets.csv", "retention.csv"];

pub(super) fn lengths(dir: &Path) -> io::Result<BTreeMap<String, u64>> {
    let mut result = BTreeMap::new();
    for name in LEDGERS {
        match fs::metadata(dir.join(name)) {
            Ok(m) => {
                result.insert(name.to_owned(), m.len());
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
        }
    }
    Ok(result)
}

pub(super) fn current(alternate: bool) -> &'static str {
    if alternate {
        "alternate.ipv4.v4"
    } else {
        "current.ipv4.v4"
    }
}
pub(super) fn raw(alternate: bool) -> &'static str {
    if alternate {
        "raw.alternate"
    } else {
        "raw"
    }
}

impl FeedState {
    pub fn current_file(&self) -> &'static str {
        current(self.alternate)
    }
    pub fn raw_file(&self) -> &'static str {
        raw(self.alternate)
    }
}

/// Own the open files so retiring a previous revision cannot interrupt a response.
pub struct FeedSnapshot {
    pub metadata: FeedState,
    pub current: File,
    pub raw: Option<File>,
    pub ledgers: BTreeMap<String, Take<File>>,
}

impl FeedSnapshot {
    /// Passive API read, independent of the exclusive ingester root lock.
    pub fn open(root: &Path, feed: FeedName) -> io::Result<Option<Self>> {
        if root.join("import.incomplete").try_exists()? {
            return Err(io::Error::other("incomplete history import"));
        }
        let dir = root.join("data/feeds").join(feed.as_str());
        let descriptor = dir.join("metadata.json");
        loop {
            let bytes = match fs::read(&descriptor) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
                other => other?,
            };
            let metadata: FeedState = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
            let result = Self::pin(&dir, metadata);
            // An update can retire or reuse a slot between any two opens.
            if fs::read(&descriptor)? == bytes {
                return result.map(Some);
            }
        }
    }

    fn pin(dir: &Path, metadata: FeedState) -> io::Result<Self> {
        let current = File::open(dir.join(metadata.current_file()))?;
        let raw = metadata
            .raw_available
            .then(|| File::open(dir.join(metadata.raw_file())))
            .transpose()?;
        let mut ledgers = BTreeMap::new();
        for (name, &length) in &metadata.ledger_bytes {
            if !LEDGERS.contains(&name.as_str()) {
                return Err(io::Error::other("invalid published ledger name"));
            }
            let file = File::open(dir.join(name))?;
            if file.metadata()?.len() < length {
                return Err(io::Error::other(format!(
                    "{name} shorter than published length"
                )));
            }
            ledgers.insert(name.clone(), file.take(length));
        }
        Ok(Self {
            metadata,
            current,
            raw,
            ledgers,
        })
    }
}
