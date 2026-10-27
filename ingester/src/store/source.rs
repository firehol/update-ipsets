use super::{files, sdk, FilterCounts, Intent, Paths};
use crate::parse::Parser;
use iprange_livedb::{AddressRange, Ipv4Key, RangeSource};
use std::{
    cell::Cell,
    io::{BufRead, Write},
    path::PathBuf,
};
pub(super) struct Parsed<'a, R: BufRead, W> {
    pub parser: Parser<R, W>,
    pub stats: PathBuf,
    batch: Vec<AddressRange<Ipv4Key>>,
    done: bool,
    rejected: &'a Cell<Option<&'static str>>,
}
impl<'a, R: BufRead, W: Write> Parsed<'a, R, W> {
    pub fn new(
        parser: Parser<R, W>,
        stats: PathBuf,
        rejected: &'a Cell<Option<&'static str>>,
    ) -> Self {
        Self {
            parser,
            stats,
            batch: Vec::with_capacity(256),
            done: false,
            rejected,
        }
    }
}
impl<R: BufRead, W: Write> RangeSource<AddressRange<Ipv4Key>> for Parsed<'_, R, W> {
    fn next_batch(&mut self) -> iprange_livedb::Result<Option<&[AddressRange<Ipv4Key>]>> {
        if self.done {
            return Ok(None);
        }
        self.batch.clear();
        for _ in 0..256 {
            match self.parser.next() {
                Some(range) => {
                    let range = range.map_err(|e| {
                        self.rejected.set(crate::extract::input_failure(&e));
                        iprange_livedb::Error::Io(e)
                    })?;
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
    paths: &Paths,
    intent: &Intent,
    metadata: &[u8],
    source: &mut S,
    rejected: &Cell<Option<&'static str>>,
) -> std::io::Result<()> {
    if iprange_livedb::creator_only_requested() {
        return Err(std::io::Error::other(
            "IPRANGE_CREATOR_ONLY conflicts with ingester shared-read policy",
        ));
    }
    let counters_path = paths.apply.join("filter.json");
    let mut counters = FilterCounts::default();
    files::json(&counters_path, &counters)?;
    let result = iprange_livedb::create_immutable_feed_v4_filtered(
        &paths.current,
        sdk::tag(b"membership"),
        paths.feed,
        Some(metadata),
        if paths.current.try_exists()? {
            iprange_livedb::PublicationPolicy::ReplaceExisting
        } else {
            iprange_livedb::PublicationPolicy::FailIfExists
        },
        source,
        &sdk::immutable_budget(),
        &sdk::cancellation(),
        &mut |range| {
            if intent.id.policy_version == 0 || range.from.0 != 0 {
                return Ok(true);
            }
            if range.to.0 == 0 {
                counters.zero += 1;
            } else if range.to.0 == u32::MAX {
                counters.full_space += 1;
            } else {
                return Ok(true);
            }
            files::json(&counters_path, &counters).map_err(iprange_livedb::Error::Io)?;
            super::checkpoint("filter.counts");
            Ok(false)
        },
    );
    let result = match result {
        Err(failure)
            if rejected.get().is_some()
                && failure.cleanup_state() == iprange_livedb::publication::CleanupState::Clean =>
        {
            return Err(crate::extract::invalid_body(
                rejected.get().expect("checked rejection"),
            ));
        }
        other => sdk::check(other)?,
    };
    if result.publication.publication != iprange_livedb::PublicationStatus::Published
        || result.cleanup_state() != iprange_livedb::publication::CleanupState::Clean
    {
        return Err(std::io::Error::other(
            "immutable publication requires recovery",
        ));
    }
    Ok(())
}
