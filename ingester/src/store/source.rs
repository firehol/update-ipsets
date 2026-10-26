use super::{files, sdk};
use crate::parse::Parser;
use iprange_livedb::{AddressRange, Ipv4Key, RangeSource};
use std::{
    io::{BufRead, Write},
    path::PathBuf,
};
pub(super) struct Parsed<R, W> {
    pub parser: Parser<R, W>,
    pub stats: PathBuf,
    batch: Vec<AddressRange<Ipv4Key>>,
    done: bool,
}
impl<R: BufRead, W: Write> Parsed<R, W> {
    pub fn new(parser: Parser<R, W>, stats: PathBuf) -> Self {
        Self {
            parser,
            stats,
            batch: Vec::with_capacity(256),
            done: false,
        }
    }
}
impl<R: BufRead, W: Write> RangeSource<AddressRange<Ipv4Key>> for Parsed<R, W> {
    fn next_batch(&mut self) -> iprange_livedb::Result<Option<&[AddressRange<Ipv4Key>]>> {
        if self.done {
            return Ok(None);
        }
        self.batch.clear();
        for _ in 0..256 {
            match self.parser.next() {
                Some(range) => {
                    let range = range.map_err(iprange_livedb::Error::Io)?;
                    self.batch.push(AddressRange {
                        from: Ipv4Key(range.from),
                        to: Ipv4Key(range.to),
                    });
                }
                None => {
                    self.done = true;
                    files::json(&self.stats, self.parser.counts())
                        .map_err(iprange_livedb::Error::Io)?;
                    break;
                }
            }
        }
        Ok((!self.batch.is_empty()).then_some(self.batch.as_slice()))
    }
}
pub(super) fn publish<S: RangeSource<AddressRange<Ipv4Key>>>(
    path: &std::path::Path,
    feed: iprange_livedb::FeedName,
    metadata: &[u8],
    source: &mut S,
) -> std::io::Result<()> {
    if iprange_livedb::creator_only_requested() {
        return Err(std::io::Error::other(
            "IPRANGE_CREATOR_ONLY conflicts with ingester shared-read policy",
        ));
    }
    let result = sdk::check(iprange_livedb::create_immutable_feed_v4(
        path,
        sdk::tag(b"membership"),
        feed,
        Some(metadata),
        if path.try_exists()? {
            iprange_livedb::PublicationPolicy::ReplaceExisting
        } else {
            iprange_livedb::PublicationPolicy::FailIfExists
        },
        source,
        &sdk::immutable_budget(),
        &sdk::cancellation(),
    ))?;
    if result.publication.publication != iprange_livedb::PublicationStatus::Published
        || result.cleanup_state() != iprange_livedb::publication::CleanupState::Clean
    {
        return Err(std::io::Error::other(
            "immutable publication requires recovery",
        ));
    }
    Ok(())
}
