use super::*;
use iprange_livedb::{DirectRange, FirstSeenRemoval};
pub(super) fn first_seen(
    paths: &Paths,
    intent: &Intent,
    current: &ImmutableReader,
    bytes: &[u8],
) -> io::Result<Journal> {
    sdk::ensure_live(&paths.first, ValueKind::Direct, ValueTag::FIRST_SEEN)?;
    let mut writer = sdk::writer(&paths.first)?;
    let metadata = sdk::check(writer.metadata_json())?;
    if decode_identity(metadata.clone())?.as_ref() == Some(&intent.id) {
        let journal: Journal = files::read_json(&paths.apply.join("journal.json"))?;
        if journal.id != intent.id {
            return Err(io::Error::other("removal journal identity mismatch"));
        }
        sdk::metadata(&mut writer, metadata.as_deref().expect("matching metadata"))?;
        sdk::close(&mut writer)?;
        return Ok(journal);
    }
    let removals = paths.apply.join("removals.ipv4.v4");
    sdk::ensure_live(&removals, ValueKind::Direct, ValueTag::FIRST_SEEN)?;
    let mut removed_writer = sdk::writer(&removals)?;
    let mut replacement =
        sdk::check(removed_writer.begin_direct_replacement(&sdk::cancellation()))?;
    let mut rows = File::create(paths.apply.join("retention.rows"))?;
    let mut refresh =
        sdk::check(writer.begin_first_seen_refresh(intent.receipt.stamp, &sdk::cancellation()))?;
    sdk::check(refresh.add_ranges_v4(&mut sdk::check(
        current.named_feed_source_v4(paths.feed.as_str()),
    )?))?;
    let mut sink =
        |batch: &[FirstSeenRemoval<iprange_livedb::Ipv4Key>]| -> iprange_livedb::Result<()> {
            let direct = batch
                .iter()
                .map(|r| DirectRange {
                    from: r.from,
                    to: r.to,
                    value: r.first_seen,
                })
                .collect::<Vec<_>>();
            replacement.add_ranges_v4_slice(&direct)?;
            for r in batch {
                let age = intent.receipt.stamp.checked_sub(r.first_seen).ok_or(
                    iprange_livedb::Error::Corrupt("first-seen timestamp exceeds update"),
                )?;
                let hours = (u64::from(age) + 1800) / 3600;
                writeln!(
                    rows,
                    "{},{},{},{}",
                    intent.receipt.stamp, r.first_seen, hours, r.addresses
                )?;
            }
            Ok(())
        };
    let finished = sdk::check(refresh.finish_input_with_removals_v4(&mut sink))?;
    let report = *finished.report();
    rows.sync_all()?;
    drop(rows);
    if !sdk::finish(sdk::check(replacement.finish_input())?, bytes)? {
        sdk::metadata(&mut removed_writer, bytes)?;
    }
    sdk::close(&mut removed_writer)?;
    let counts: Counts = files::read_json(&paths.apply.join("parse.json"))?;
    let state = FeedState {
        receipt: intent.receipt.clone(),
        counts,
        filtered: if intent.id.policy_version == 0 {
            FilterCounts::default()
        } else {
            files::read_json(&paths.apply.join("filter.json"))?
        },
        policy_version: intent.id.policy_version,
        entries: report.input_normalized_interval_count,
        addresses: report.after_addresses.lo(),
        added: report.added_addresses.lo(),
        removed: report.removed_addresses.lo(),
        history: intent.history.clone(),
        parent: intent.parent.clone(),
    };
    ledger::rows(
        &paths.apply.join("history.rows"),
        &format!(
            "{},{},{}\n",
            state.receipt.stamp, state.entries, state.addresses
        ),
    )?;
    ledger::rows(
        &paths.apply.join("changesets.rows"),
        &format!(
            "{},{},{}\n",
            state.receipt.stamp, state.added, state.removed
        ),
    )?;
    let mut appends = Vec::new();
    for (name, header, rows) in [
        (
            "retention.csv",
            "date_removed,date_added,hours,ips\n",
            "retention.rows",
        ),
        (
            "history.csv",
            "DateTime,Entries,UniqueIPs\n",
            "history.rows",
        ),
        (
            "changesets.csv",
            "DateTime,IPsAdded,IPsRemoved\n",
            "changesets.rows",
        ),
    ] {
        appends.push(ledger::prepare(
            &paths.dir,
            &paths.apply,
            name,
            header,
            &paths.apply.join(rows),
        )?);
    }
    let journal = Journal {
        id: intent.id.clone(),
        state,
        appends,
    };
    files::json(&paths.apply.join("journal.json"), &journal)?;
    checkpoint("removal_journal");
    if !sdk::finish(finished, bytes)? {
        sdk::metadata(&mut writer, bytes)?;
    }
    sdk::close(&mut writer)?;
    Ok(journal)
}
pub(super) fn recent(paths: &Paths, intent: &Intent, minutes: u64, bytes: &[u8]) -> io::Result<()> {
    sdk::ensure_live(&paths.recent, ValueKind::Direct, sdk::tag(b"removed_at"))?;
    let mut writer = sdk::writer(&paths.recent)?;
    let metadata = sdk::check(writer.metadata_json())?;
    if decode_identity(metadata.clone())?.as_ref() == Some(&intent.id) {
        sdk::metadata(&mut writer, metadata.as_deref().expect("matching metadata"))?;
        return sdk::close(&mut writer);
    }
    let cutoff = intent.receipt.stamp.saturating_sub((minutes * 60) as u32);
    let mut old = sdk::reader(&paths.recent)?;
    let mut removed = sdk::reader(&paths.apply.join("removals.ipv4.v4"))?;
    let mut tx = sdk::check(writer.begin_direct_transaction(&sdk::cancellation()))?;
    {
        let mut source = sdk::check(old.direct_range_source_v4())?;
        while let Some(batch) = sdk::check(source.next_batch())? {
            for r in batch {
                if r.value <= cutoff {
                    sdk::check(tx.clear_v4(r.from, r.to))?;
                }
            }
        }
        let mut source = sdk::check(removed.direct_range_source_v4())?;
        while let Some(batch) = sdk::check(source.next_batch())? {
            for r in batch {
                sdk::check(tx.assign_v4(r.from, r.to, intent.receipt.stamp))?;
            }
        }
    }
    sdk::close_reader(&mut old)?;
    sdk::close_reader(&mut removed)?;
    sdk::check(tx.set_metadata_json(bytes))?;
    sdk::committed(sdk::check(tx.commit())?)?;
    sdk::close(&mut writer)
}
pub(super) fn central(paths: &Paths, intent: &Intent, current: &ImmutableReader) -> io::Result<()> {
    sdk::ensure_live(
        &paths.central,
        ValueKind::Membership,
        sdk::tag(b"membership"),
    )?;
    let mut reader = sdk::reader(&paths.central)?;
    let exists = sdk::check(reader.lookup_feed(paths.feed.as_str()))?.is_some();
    sdk::close_reader(&mut reader)?;
    let mut writer = sdk::writer(&paths.central)?;
    let metadata = sdk::check(writer.metadata_json())?;
    let mut identities: BTreeMap<String, Identity> = metadata
        .as_deref()
        .map(|b| serde_json::from_slice(b).map_err(io::Error::other))
        .transpose()?
        .unwrap_or_default();
    if identities.get(paths.feed.as_str()) == Some(&intent.id) {
        if !exists {
            return Err(io::Error::other("central metadata names a missing feed"));
        }
        sdk::metadata(&mut writer, metadata.as_deref().expect("matching metadata"))?;
        return sdk::close(&mut writer);
    }
    identities.insert(paths.feed.as_str().into(), intent.id.clone());
    let bytes = serde_json::to_vec(&identities).map_err(io::Error::other)?;
    let mut source = sdk::check(current.named_feed_source_v4(paths.feed.as_str()))?;
    let finished = if exists {
        let mut workflow = sdk::check(writer.begin_replace_feed(paths.feed, &sdk::cancellation()))?;
        sdk::check(workflow.add_ranges_v4(&mut source))?;
        sdk::check(workflow.finish_input())?
    } else {
        let mut workflow = sdk::check(writer.begin_create_feed(paths.feed, &sdk::cancellation()))?;
        sdk::check(workflow.add_ranges_v4(&mut source))?;
        sdk::check(workflow.finish_input())?
    };
    if !sdk::finish(finished, &bytes)? {
        sdk::metadata(&mut writer, &bytes)?;
    }
    sdk::close(&mut writer)
}
