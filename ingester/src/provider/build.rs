//! Adapters retain provider precedence; SDK owns physical map construction.
use super::{
    records::{self, Label, Order, Records, Row},
    Family,
};
use crate::store::sdk;
use iprange_livedb::*;
use std::{
    fs::File,
    io::{self, BufReader},
    path::Path,
};

struct Rows<'a> {
    input: BufReader<File>,
    cancel: CancellationToken,
    family: u8,
    revisions: &'a [[u32; 2]],
    labels: &'a [Label],
    pending: Option<Row>,
    normalize: bool,
}
impl Rows<'_> {
    fn raw(&mut self) -> io::Result<Option<Row>> {
        while let Some(r) = Row::read(&mut self.input)? {
            if self.cancel.is_cancelled() {
                return Err(io::Error::other("provider build cancelled"));
            }
            if !matches!(r.family, 4 | 6)
                || r.label as usize >= self.labels.len()
                || r.from > r.to
                || (r.family == 4 && r.to > u32::MAX as u128)
            {
                return Err(io::Error::other("invalid provider spool row"));
            }
            if r.family == self.family
                && r.revision == self.revisions[r.label as usize][usize::from(r.family == 6)]
            {
                return Ok(Some(r));
            }
        }
        Ok(None)
    }
    fn next(&mut self) -> io::Result<Option<Row>> {
        if !self.normalize {
            return self.raw();
        }
        let initial = match self.pending.take() {
            Some(row) => Some(row),
            None => self.raw()?,
        };
        let Some(mut last) = initial else {
            return Ok(None);
        };
        while let Some(mut cur) = self.raw()? {
            let (Label::Asn(last_asn, last_name), Label::Asn(cur_asn, cur_name)) = (
                &self.labels[last.label as usize],
                &self.labels[cur.label as usize],
            ) else {
                return Err(io::Error::other("ASN row dictionary mismatch"));
            };
            if cur.from <= last.to.saturating_add(1) && last_asn == cur_asn {
                last.to = last.to.max(cur.to);
                if last_name.is_empty() && !cur_name.is_empty() {
                    last.label = cur.label
                }
            } else if cur.to <= last.to {
                continue;
            } else {
                cur.from = cur.from.max(last.to.saturating_add(1));
                self.pending = Some(cur);
                return Ok(Some(last));
            }
        }
        Ok(Some(last))
    }
}
macro_rules! direct {
    ($name:ident,$key:ident,$convert:path,$create:ident) => {
        fn $name(
            rows: Rows<'_>,
            dest: &Path,
            metadata: &[u8],
            ids: &[u32],
            order: ImmutableInputOrder,
        ) -> io::Result<()> {
            struct Source<'a> {
                rows: Rows<'a>,
                ids: &'a [u32],
                batch: Vec<DirectRange<$key>>,
            }
            impl RangeSource<DirectRange<$key>> for Source<'_> {
                fn next_batch(&mut self) -> iprange_livedb::Result<Option<&[DirectRange<$key>]>> {
                    self.batch.clear();
                    for _ in 0..256 {
                        let Some(r) = self.rows.next().map_err(Error::Io)? else {
                            break;
                        };
                        self.batch.push(DirectRange {
                            from: $convert(r.from),
                            to: $convert(r.to),
                            value: self.ids[r.label as usize],
                        });
                    }
                    Ok((!self.batch.is_empty()).then_some(&self.batch))
                }
            }
            let cancel = rows.cancel.clone();
            let mut source = Source {
                rows,
                ids,
                batch: Vec::with_capacity(256),
            };
            finish($create(
                dest,
                sdk::tag(b"provider-asn"),
                Some(metadata),
                PublicationPolicy::FailIfExists,
                &mut source,
                order,
                &sdk::immutable_budget(),
                &cancel,
            ))
        }
    };
}
fn v4(value: u128) -> Ipv4Key {
    Ipv4Key(value as u32)
}
direct!(direct4, Ipv4Key, v4, create_immutable_direct_v4);
direct!(
    direct6,
    Ipv6Key,
    Ipv6Key::from_u128,
    create_immutable_direct_v6
);
macro_rules! named {
    ($name:ident,$key:ident,$convert:path,$create:ident) => {
        fn $name(
            rows: Rows<'_>,
            dest: &Path,
            metadata: &[u8],
            names: &[FeedName],
            ids: &[u32],
        ) -> io::Result<()> {
            struct Source<'a> {
                rows: Rows<'a>,
                names: &'a [FeedName],
                ids: &'a [u32],
                name: [FeedName; 1],
            }
            impl ImmutableMembershipSource<$key> for Source<'_> {
                fn next_range(
                    &mut self,
                ) -> iprange_livedb::Result<Option<ImmutableMembershipRange<'_, $key>>> {
                    let Some(r) = self.rows.next().map_err(Error::Io)? else {
                        return Ok(None);
                    };
                    self.name[0] = self.names[self.ids[r.label as usize] as usize];
                    Ok(Some(ImmutableMembershipRange {
                        from: $convert(r.from),
                        to: $convert(r.to),
                        feeds: &self.name,
                    }))
                }
            }
            let cancel = rows.cancel.clone();
            let mut source = Source {
                rows,
                names,
                ids,
                name: [FeedName::new("unused").unwrap()],
            };
            finish($create(
                dest,
                sdk::tag(b"provider-geo"),
                Some(metadata),
                PublicationPolicy::FailIfExists,
                names,
                &mut source,
                ImmutableInputOrder::Unordered,
                &sdk::immutable_budget(),
                &cancel,
            ))
        }
    };
}
named!(named4, Ipv4Key, v4, create_immutable_membership_v4);
named!(
    named6,
    Ipv6Key,
    Ipv6Key::from_u128,
    create_immutable_membership_v6
);
fn finish(outcome: ImmutableBuildOutcome) -> io::Result<()> {
    let result = match outcome {
        Ok(result) => result,
        Err(failure)
            if failure.cleanup_state() == publication::CleanupState::Clean
                && matches!(
                    failure.cause.code,
                    ErrorCode::InsufficientResourceBudget
                        | ErrorCode::PageSpaceExhausted
                        | ErrorCode::WorkLimitTooSmall
                ) =>
        {
            return Err(super::invalid("provider SDK resource limit"));
        }
        Err(failure) if failure.cleanup_state() != publication::CleanupState::Clean => {
            return Err(io::Error::other("provider SDK build requires cleanup"))
        }
        Err(failure) => {
            return Err(io::Error::other(format!(
                "provider SDK build failed ({:?})",
                failure.cause.code
            )))
        }
    };
    if result.publication.publication != PublicationStatus::Published
        || result.cleanup_state() != publication::CleanupState::Clean
    {
        return Err(io::Error::other(
            "provider SDK publication requires recovery",
        ));
    }
    Ok(())
}
#[allow(clippy::too_many_arguments)]
pub(super) fn family(
    records: &mut Records,
    work: &Path,
    dest: &Path,
    family: Family,
    kind: &str,
    caida: bool,
    normalize: bool,
    metadata: &[u8],
    ids: &[u32],
    names: &[FeedName],
) -> io::Result<()> {
    let path = if kind == "asn" {
        records::sort(
            records,
            work,
            if caida { Order::Caida } else { Order::Address },
        )?
    } else {
        records.finish()?;
        records.path.clone()
    };
    let rows = Rows {
        input: BufReader::new(File::open(path)?),
        cancel: records.cancel.clone(),
        family: if family == Family::Ipv4 { 4 } else { 6 },
        labels: &records.labels,
        revisions: &records.revisions,
        pending: None,
        normalize,
    };
    let order = if caida {
        ImmutableInputOrder::Unordered
    } else {
        ImmutableInputOrder::OrderedDisjoint
    };
    match (kind, family) {
        ("asn", Family::Ipv4) => direct4(rows, dest, metadata, ids, order),
        ("asn", Family::Ipv6) => direct6(rows, dest, metadata, ids, order),
        (_, Family::Ipv4) => named4(rows, dest, metadata, names, ids),
        (_, Family::Ipv6) => named6(rows, dest, metadata, names, ids),
        _ => Err(io::Error::other("expected single output family")),
    }
}
