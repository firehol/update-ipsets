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
        File::open(&paths.first)?.sync_all()?;
        sdk::close(&mut writer)?;
        return Ok(journal);
    }
    let removals = paths.apply.join("removals.ipv4.v4");
    sdk::ensure_live(&removals, ValueKind::Direct, ValueTag::FIRST_SEEN)?;
    let mut removed_writer = sdk::writer(&removals)?;
    let mut replacement =
        sdk::check(removed_writer.begin_direct_replacement(&sdk::cancellation()))?;
    let mut rows = io::BufWriter::new(File::create(paths.apply.join("retention.rows"))?);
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
    // Only the checksummed retention batch is replayed.
    rows.flush()?;
    drop(rows);
    if !sdk::finish(sdk::check(replacement.finish_input())?, bytes)? {
        sdk::metadata(&mut removed_writer, bytes)?;
    }
    sdk::close(&mut removed_writer)?;
    let counts: Counts = files::read_json(&paths.apply.join("parse.json"))?;
    let prior = paths.dir.join("metadata.json");
    let observations = if prior.try_exists()? {
        let previous = files::read_json::<FeedState>(&prior)?;
        if previous.ledger_bytes != snapshot::lengths(&paths.dir)? {
            return Err(io::Error::other(
                "ledger length differs from published metadata",
            ));
        }
        previous.observations.max(1).saturating_add(1)
    } else {
        1
    };
    let mut state = FeedState {
        alternate: paths.alternate,
        raw_available: intent.parent.is_none() && !intent.derived,
        ledger_bytes: BTreeMap::new(),
        observations,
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
    for append in &appends {
        let end = append
            .offset
            .checked_add(append.length)
            .ok_or_else(|| io::Error::other("ledger length overflow"))?;
        state.ledger_bytes.insert(append.name.clone(), end);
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
        File::open(&paths.recent)?.sync_all()?;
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
fn changed_ranges(
    path: &Path,
    id: &Identity,
    added: bool,
    expected: u64,
    mut apply: impl FnMut(Ipv4Key, Ipv4Key) -> io::Result<()>,
) -> io::Result<()> {
    if expected == 0 {
        return Ok(());
    }
    let mut reader = sdk::reader(path)?;
    if decode_identity(sdk::check(reader.metadata_json())?)?.as_ref() != Some(id) {
        return Err(io::Error::other("central delta identity mismatch"));
    }
    let mut count = 0u64;
    {
        let mut source = sdk::check(reader.direct_range_source_v4())?;
        while let Some(batch) = sdk::check(source.next_batch())? {
            for r in batch {
                // Strictly increasing observation stamps distinguish additions from survivors.
                if added && r.value != id.stamp {
                    continue;
                }
                apply(r.from, r.to)?;
                count += u64::from(r.to.0) - u64::from(r.from.0) + 1;
            }
        }
    }
    sdk::close_reader(&mut reader)?;
    if count != expected {
        return Err(io::Error::other("central delta count mismatch"));
    }
    Ok(())
}
pub(super) fn central(entries: &[(&Paths, &Journal)]) -> io::Result<()> {
    let Some(&(paths, _)) = entries.first() else {
        return Ok(());
    };
    sdk::ensure_live(
        &paths.central,
        ValueKind::Membership,
        sdk::tag(b"membership"),
    )?;
    let mut reader = sdk::reader(&paths.central)?;
    let mut writer = sdk::writer(&paths.central)?;
    let metadata = sdk::check(writer.metadata_json())?;
    let mut identities: BTreeMap<String, Identity> = metadata
        .as_deref()
        .map(|b| serde_json::from_slice(b).map_err(io::Error::other))
        .transpose()?
        .unwrap_or_default();
    let mut published = 0;
    for &(paths, journal) in entries {
        let exists = sdk::check(reader.lookup_feed(paths.feed.as_str()))?.is_some();
        if identities.get(paths.feed.as_str()) == Some(&journal.id) {
            if !exists {
                return Err(io::Error::other("central metadata names a missing feed"));
            }
            published += 1;
            continue;
        }
        let prior = paths.dir.join("metadata.json");
        let previous = if prior.try_exists()? {
            Some(Identity::from_state(paths.feed, &files::read_json(&prior)?))
        } else {
            None
        };
        if exists != previous.is_some()
            || identities.get(paths.feed.as_str()) != previous.as_ref()
            || previous.is_some_and(|p| p.stamp >= journal.id.stamp)
        {
            return Err(io::Error::other("central predecessor mismatch"));
        }
        identities.insert(paths.feed.as_str().into(), journal.id.clone());
    }
    sdk::close_reader(&mut reader)?;
    if published != 0 {
        if published != entries.len() {
            return Err(io::Error::other("partially published central batch"));
        }
        // An interrupted process may have written the header before its final sync.
        File::open(&paths.central)?.sync_all()?;
        return sdk::close(&mut writer);
    }
    let bytes = serde_json::to_vec(&identities).map_err(io::Error::other)?;
    let mut tx = sdk::check(writer.begin_membership_transaction(&sdk::cancellation()))?;
    for &(paths, journal) in entries {
        let feed = sdk::check(tx.ensure_feed(paths.feed))?;
        if journal.state.removed != 0 || journal.state.added != 0 {
            let empty = sdk::check(tx.empty_membership())?;
            let one = sdk::check(tx.add_feed(empty, feed))?;
            for (path, operation, count) in [
                (
                    paths.apply.join("removals.ipv4.v4"),
                    MembershipOperation::Difference,
                    journal.state.removed,
                ),
                (
                    paths.first.clone(),
                    MembershipOperation::Union,
                    journal.state.added,
                ),
            ] {
                changed_ranges(
                    &path,
                    &journal.id,
                    operation == MembershipOperation::Union,
                    count,
                    |from, to| {
                        if !sdk::check(tx.apply_v4(from, to, one, operation))? {
                            return Err(io::Error::other("central delta had no effect"));
                        }
                        Ok(())
                    },
                )?;
            }
        }
    }
    sdk::check(tx.set_metadata_json(&bytes))?;
    sdk::committed(sdk::check(tx.commit())?)?;
    sdk::close(&mut writer)
}
