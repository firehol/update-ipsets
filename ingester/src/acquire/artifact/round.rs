//! A transferred buildzone is eligible for replay only during its unfinished fan-out.
use super::*;
use crate::{hash, store::files};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pending {
    identity: String,
    bytes: u64,
    sha256: String,
}

pub(super) struct Round {
    parent: FeedName,
    directory: PathBuf,
    identity: String,
    limit: u64,
}

fn identity(parent: FeedName, config: &Artifact) -> io::Result<String> {
    let encoded = serde_json::to_vec(&(
        parent.as_str(),
        &config.kind,
        &config.rsync_url,
        config.max_download_size,
        config.frequency,
    ))
    .map_err(io::Error::other)?;
    Ok(hash::hex(&Sha256::digest(encoded)))
}

fn invalid() -> io::Error {
    io::Error::other("invalid artifact fan-out state")
}

impl Round {
    pub(super) fn check(&self, parent: FeedName, config: &Artifact) -> io::Result<()> {
        if self.parent != parent || self.identity != identity(parent, config)? {
            return Err(invalid());
        }
        Ok(())
    }

    fn marker(&self) -> PathBuf {
        self.directory.join("fanout.json")
    }

    fn body(&self) -> io::Result<(u64, String)> {
        let path = self.directory.join("buildzone");
        let meta = fs::symlink_metadata(&path)?;
        if !meta.is_file() || meta.len() > self.limit {
            return Err(invalid());
        }
        store::digest(&path)
    }

    pub(super) fn begin(&self, raw: &Path) -> io::Result<()> {
        if raw != self.directory.join("buildzone") || job::regular(&self.marker())? {
            return Err(invalid());
        }
        let (bytes, sha256) = self.body()?;
        files::json(
            &self.marker(),
            &Pending {
                identity: self.identity.clone(),
                bytes,
                sha256,
            },
        )
    }

    fn resume(&self) -> io::Result<Option<PathBuf>> {
        let marker = self.marker();
        if !job::regular(&marker)? {
            return Ok(None);
        }
        if fs::metadata(&marker)?.len() > 1024 {
            return Err(invalid());
        }
        let pending: Pending = files::read_json(&marker).map_err(|_| invalid())?;
        if pending.identity.len() != 64 || !pending.identity.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(invalid());
        }
        if pending.identity != self.identity {
            // A new upstream needs a fresh transfer. Retain the prior body until success.
            files::remove(&marker)?;
            return Ok(None);
        }
        if self.body()? != (pending.bytes, pending.sha256) {
            return Err(invalid());
        }
        Ok(Some(self.directory.join("buildzone")))
    }
}

impl Session {
    pub(crate) fn scheduled(root: &Root, parent: FeedName, config: &Artifact) -> io::Result<Self> {
        let round = Round {
            parent,
            directory: spool(root, parent)?,
            identity: identity(parent, config)?,
            limit: body_limit(config.max_download_size),
        };
        let mut parents = BTreeMap::new();
        if let Some(raw) = round.resume()? {
            parents.insert(parent, Ok(raw));
        }
        Ok(Self {
            parents,
            round: Some(round),
        })
    }

    /// The caller settles every child before retiring the replay marker.
    pub(crate) fn finish_round(&mut self, root: &Root, parent: FeedName) -> io::Result<()> {
        let round = self.round.as_ref().ok_or_else(invalid)?;
        if round.parent != parent || round.directory != spool(root, parent)? {
            return Err(invalid());
        }
        match self.parents.get(&parent) {
            Some(Ok(_)) => files::remove(&round.marker())?,
            Some(Err(CachedFailure::Manager | CachedFailure::Storage(_))) => return Err(invalid()),
            _ => {}
        }
        self.parents.clear();
        self.round = None;
        Ok(())
    }
}
