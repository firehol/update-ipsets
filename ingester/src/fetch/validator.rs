//! A validator describes a particular request and applied representation.
//! Keep the applied binding alongside an inbox candidate until application
//! succeeds. Rejection or a crash cannot promote the candidate by itself.
use super::{Error, Receipt};
use crate::{layout::Root, store::files};
use iprange_livedb::FeedName;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Serialize, Deserialize)]
struct Binding {
    identity: String,
    receipt: Receipt,
    last_modified: Option<u64>,
}

#[derive(Serialize, Deserialize)]
struct Records {
    applied: Option<Binding>,
    latest: Binding,
}

struct Cache {
    path: PathBuf,
    identity: String,
    applied: Option<Binding>,
}

#[derive(Default)]
pub(super) struct Prior<'a> {
    pub previous: Option<&'a Receipt>,
    pub last_modified: Option<u64>,
    reuse_hash: bool,
    cache: Option<Cache>,
}

impl<'a> Prior<'a> {
    pub fn component(last_modified: Option<u64>) -> Self {
        Self {
            last_modified,
            ..Self::default()
        }
    }

    pub fn load(
        root: &Root,
        feed: FeedName,
        previous: Option<&'a Receipt>,
        identity: String,
    ) -> Result<Self, Error> {
        let path = files::dir(&root.path().join("spool"), "validators")?
            .join(format!("{}.json", feed.as_str()));
        let applied = if previous.is_some() && path.try_exists()? {
            let records: Records = files::read_json(&path)?;
            [Some(records.latest), records.applied]
                .into_iter()
                .flatten()
                .find(|b| Some(&b.receipt) == previous)
        } else {
            None
        };
        let matching = applied.as_ref().filter(|b| b.identity == identity);
        // M1 had no request identity. A full, byte-identical download must
        // preserve its policy-0 membership and original history.
        let legacy = if let Some(receipt) = previous.filter(|_| applied.is_none()) {
            crate::store::state(root, feed)?
                .is_some_and(|s| s.policy_version == 0 && s.receipt == *receipt)
        } else {
            false
        };
        Ok(Self {
            previous,
            last_modified: matching.and_then(|b| b.last_modified),
            reuse_hash: matching.is_some() || legacy,
            cache: Some(Cache {
                path,
                identity,
                applied,
            }),
        })
    }

    pub fn unchanged(&self, hash: &str) -> bool {
        self.reuse_hash && self.previous.is_some_and(|p| p.hash == hash)
    }

    pub fn refresh(self, last_modified: Option<u64>) -> Result<(), Error> {
        if self.last_modified != last_modified
            || self.cache.as_ref().is_some_and(|c| c.applied.is_none())
        {
            let previous = self.previous.expect("hash reuse requires a receipt");
            self.save(previous, last_modified, false)?;
        }
        Ok(())
    }

    pub fn stage(self, receipt: &Receipt) -> Result<(), Error> {
        self.save(receipt, receipt.last_modified, true)
    }

    fn save(
        self,
        receipt: &Receipt,
        last_modified: Option<u64>,
        candidate: bool,
    ) -> Result<(), Error> {
        if let Some(cache) = self.cache {
            files::json(
                &cache.path,
                &Records {
                    applied: cache.applied.filter(|_| candidate),
                    latest: Binding {
                        identity: cache.identity,
                        receipt: receipt.clone(),
                        last_modified,
                    },
                },
            )?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn matched(previous: Option<&'a Receipt>) -> Self {
        Self {
            previous,
            reuse_hash: true,
            last_modified: previous.and_then(|p| p.last_modified),
            cache: None,
        }
    }
}

pub(crate) fn matches_source(
    root: &Root,
    feed: FeedName,
    source: &crate::catalog::Source,
    receipt: &Receipt,
) -> std::io::Result<bool> {
    let path = root
        .path()
        .join("spool/validators")
        .join(format!("{}.json", feed.as_str()));
    if !path.try_exists()? {
        return Ok(false);
    }
    let records: Records = files::read_json(&path)?;
    let Ok(fetcher) = super::Fetcher::for_source(source) else {
        return Ok(false);
    };
    let url = if source.static_entries.is_empty() {
        let Some(url) = source.url.as_deref() else {
            return Ok(false);
        };
        let Ok(url) = crate::acquire::expand(url, |key| std::env::var(key).ok()) else {
            return Ok(false);
        };
        url
    } else {
        let body = source.static_entries.join("\n") + "\n";
        use sha2::{Digest, Sha256};
        if crate::hash::hex(&Sha256::digest(body.as_bytes())) != receipt.hash {
            return Ok(false);
        }
        String::new()
    };
    Ok(records.latest.receipt == *receipt
        && records.latest.identity == fetcher.request_digest(&url))
}
