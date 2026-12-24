use super::*;
use sha2::{Digest, Sha256};
pub(super) fn publish(
    root: &Root,
    paths: &Paths,
    intent: &Intent,
    metadata: &[u8],
) -> io::Result<()> {
    let parent = FeedName::new(
        intent
            .parent
            .as_deref()
            .ok_or_else(|| io::Error::other("window parent missing"))?,
    )
    .map_err(io::Error::other)?;
    let parent_state = state(root, parent)?
        .ok_or_else(|| io::Error::other("window parent has no applied state"))?;
    let minutes = intent
        .history
        .first()
        .copied()
        .ok_or_else(|| io::Error::other("window length missing"))?;
    if receipt(&parent_state, minutes) != intent.receipt {
        return Err(io::Error::other(
            "window parent advanced during pending publication",
        ));
    }
    let directory = root.path().join("data/feeds").join(parent.as_str());
    let current = sdk::check(ImmutableReader::open(
        directory.join(parent_state.current_file()),
    ))?;
    let mut recent = sdk::reader(&directory.join("recent_removed.ipv4.v4"))?;
    let cutoff = intent.receipt.stamp.saturating_sub((minutes * 60) as u32);
    {
        let mut source = Union {
            current: sdk::check(current.named_feed_source_v4(parent.as_str()))?,
            recent: sdk::check(recent.direct_range_source_v4())?,
            cutoff,
            batch: Vec::with_capacity(256),
            current_done: false,
        };
        // Derived inputs have no text parsing diagnostics.
        files::json(&paths.apply.join("parse.json"), &Counts::default())?;
        source::publish(
            paths,
            intent,
            metadata,
            &mut source,
            &std::cell::Cell::new(None),
        )?;
    }
    sdk::close_reader(&mut recent)
}
pub(super) fn receipt(parent: &FeedState, minutes: u64) -> Receipt {
    let hash = crate::hash::hex(&Sha256::digest(
        format!(
            "window:{}:{}:{}",
            parent.receipt.stamp, parent.receipt.hash, minutes
        )
        .as_bytes(),
    ));
    Receipt {
        hash,
        stamp: parent.receipt.stamp,
        fetched_at: parent.receipt.fetched_at,
        last_modified: None,
    }
}
pub(crate) fn build(root: &Root, parent: FeedName, diagnostics: &mut impl Write) -> io::Result<()> {
    let Some(parent_state) = state(root, parent)? else {
        return Ok(());
    };
    if parent_state.parent.is_some() {
        return Ok(());
    }
    let mut history = parent_state.history.clone();
    history.sort_unstable();
    history.dedup();
    for minutes in history {
        let name = format!("{}_{}d", parent.as_str(), minutes / 1440);
        let feed = FeedName::new(&name).map_err(io::Error::other)?;
        let receipt = receipt(&parent_state, minutes);
        if let Some(existing) = state(root, feed)? {
            if existing.parent.as_deref() != Some(parent.as_str()) {
                return Err(io::Error::other("window name collides with another feed"));
            }
            if existing.receipt == receipt {
                continue;
            }
        }
        let paths = Paths::new(root, feed)?;
        let intent_path = paths.apply.join("intent.json");
        let intent = if intent_path.try_exists()? {
            files::read_json(&intent_path)?
        } else {
            let intent = Intent {
                derived: false,
                id: Identity {
                    feed: name,
                    stamp: receipt.stamp,
                    hash: receipt.hash.clone(),
                    policy_version: 1,
                },
                receipt,
                processors: Vec::new(),
                history: vec![minutes],
                parent: Some(parent.as_str().into()),
            };
            files::json(&intent_path, &intent)?;
            intent
        };
        apply_intent(root, &paths, &intent, diagnostics)?;
        checkpoint("window");
    }
    Ok(())
}
struct Union<'a> {
    current: FeedRangeSourceV4<'a>,
    recent: DirectRangeSourceV4<'a>,
    cutoff: u32,
    batch: Vec<AddressRange<iprange_livedb::Ipv4Key>>,
    current_done: bool,
}
impl RangeSource<AddressRange<iprange_livedb::Ipv4Key>> for Union<'_> {
    fn next_batch(
        &mut self,
    ) -> iprange_livedb::Result<Option<&[AddressRange<iprange_livedb::Ipv4Key>]>> {
        if !self.current_done {
            if let Some(batch) = self.current.next_batch()? {
                return Ok(Some(batch));
            }
            self.current_done = true;
        }
        loop {
            let Some(batch) = self.recent.next_batch()? else {
                return Ok(None);
            };
            self.batch.clear();
            self.batch
                .extend(
                    batch
                        .iter()
                        .filter(|r| r.value > self.cutoff)
                        .map(|r| AddressRange {
                            from: r.from,
                            to: r.to,
                        }),
                );
            if !self.batch.is_empty() {
                return Ok(Some(&self.batch));
            }
        }
    }
}
