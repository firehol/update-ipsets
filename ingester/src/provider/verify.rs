//! Validate SDK structure and the application-owned mapping dictionary separately.
use super::{publish, Family, Label, Manifest};
use crate::store::sdk;
use iprange_livedb::{validation::*, *};
use std::{io, path::Path};
pub(super) fn header(reader: &ImmutableReader, m: &Manifest, family: Family) -> io::Result<()> {
    let info = reader.info();
    let expected = if family == Family::Ipv4 {
        AddressFamily::Ipv4
    } else {
        AddressFamily::Ipv6
    };
    let (kind, tag) = match m.kind.as_str() {
        "asn" => (ValueKind::Direct, sdk::tag(b"provider-asn")),
        "geoip" => (ValueKind::Membership, sdk::tag(b"provider-geo")),
        _ => return Err(io::Error::other("unknown provider mapping kind")),
    };
    if info.address_family != expected
        || info.value_kind != kind
        || info.structure_kind != StructureKind::None
        || info.value_tag != tag
    {
        return Err(io::Error::other("provider SDK header mismatch"));
    }
    Ok(())
}
pub(super) fn dictionary(
    reader: &ImmutableReader,
    m: &Manifest,
    labels: &[Label],
) -> io::Result<()> {
    if labels.windows(2).any(|pair| pair[0] >= pair[1])
        || labels.iter().any(|l| {
            !matches!(
                (m.kind.as_str(), l),
                ("asn", Label::Asn(..)) | ("geoip", Label::Country(..))
            )
        })
    {
        return Err(io::Error::other("invalid provider dictionary"));
    }
    if m.kind != "geoip" {
        return Ok(());
    }
    if reader.info().active_feed_count != labels.len() as u64 {
        return Err(io::Error::other("provider catalog size mismatch"));
    }
    let mut seen = vec![false; labels.len()];
    let mut cursor = sdk::check(reader.feed_cursor())?;
    while let Some(feed) = sdk::check(cursor.next_feed())? {
        let value = feed
            .name
            .as_str()
            .strip_prefix("label")
            .and_then(|s| s.parse::<usize>().ok())
            .ok_or_else(|| io::Error::other("invalid provider catalog label"))?;
        if value >= seen.len() || seen[value] || feed.name.as_str() != format!("label{value}") {
            return Err(io::Error::other("provider catalog label mismatch"));
        }
        seen[value] = true;
    }
    if seen.iter().any(|present| !present) {
        return Err(io::Error::other("provider catalog label missing"));
    }
    Ok(())
}
pub(super) fn candidate(
    path: &Path,
    m: &Manifest,
    family: Family,
    expected_labels: &[Label],
    cancel: &CancellationToken,
) -> io::Result<()> {
    let result = validate(
        path,
        ValidationMode::ImmutableCurrent,
        &ValidationBudget::heap_only(64 * 1024 * 1024, 4),
        cancel,
        &mut |_: &ValidationFinding| Ok(ValidationSinkControl::Continue),
    )
    .map_err(|failure| {
        if failure.cleanup_state() != publication::CleanupState::Clean
            || failure.source_cleanup.is_some()
        {
            return io::Error::other("provider validation requires SDK cleanup");
        }
        io::Error::other(failure.cause)
    })?;
    if !result.valid {
        return Err(io::Error::other("provider SDK validation failed"));
    }
    let (reader, metadata) = publish::open_with_metadata(path, m, family)?;
    let info = reader.info();
    let generation = result
        .generation
        .ok_or_else(|| io::Error::other("provider validation generation missing"))?;
    if generation.database_id != info.database_id
        || generation.transaction_id != info.transaction_id
        || generation.commit_nonce != info.commit_nonce
        || generation.page_count != info.page_count
    {
        return Err(io::Error::other("provider changed during validation"));
    }
    if metadata.labels != expected_labels {
        return Err(io::Error::other(
            "provider candidate dictionary differs from decoded input",
        ));
    }
    if m.kind == "asn" {
        fn check<K>(
            mut source: impl RangeSource<DirectRange<K>>,
            count: usize,
            cancel: &CancellationToken,
        ) -> io::Result<()> {
            while let Some(rows) = sdk::check(source.next_batch())? {
                if cancel.is_cancelled() {
                    return Err(io::Error::other("provider validation cancelled"));
                }
                if rows.iter().any(|r| r.value as usize >= count) {
                    return Err(io::Error::other(
                        "provider direct value has no dictionary tuple",
                    ));
                }
            }
            Ok(())
        }
        match family {
            Family::Ipv4 => check(
                sdk::check(reader.direct_range_source_v4())?,
                metadata.labels.len(),
                cancel,
            )?,
            Family::Ipv6 => check(
                sdk::check(reader.direct_range_source_v6())?,
                metadata.labels.len(),
                cancel,
            )?,
            Family::Both => return Err(io::Error::other("expected single provider family")),
        }
    }
    Ok(())
}
