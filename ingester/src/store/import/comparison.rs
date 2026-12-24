//! Compare two frozen Go trees with the Rust database before and after replay.
use super::*;
use serde_json::{json, Value};

fn current(dir: &Path, name: &str) -> io::Result<Vec<Span>> {
    let reader = sdk::check(ImmutableReader::open(dir.join(name).join(
        files::read_json::<FeedState>(&dir.join(name).join("metadata.json"))?.current_file(),
    )))?;
    let mut source = sdk::check(reader.named_feed_source_v4(name))?;
    let mut out = vec![];
    while let Some(batch) = sdk::check(source.next_batch())? {
        out.extend(batch.iter().map(|r| (r.from.0, r.to.0, 1)));
    }
    Ok(out)
}

fn dates(dir: &Path, part: &str) -> io::Result<Vec<Span>> {
    let mut reader = sdk::reader(&dir.join(part))?;
    let mut out = vec![];
    {
        let mut source = sdk::check(reader.direct_range_source_v4())?;
        while let Some(batch) = sdk::check(source.next_batch())? {
            out.extend(batch.iter().map(|r| (r.from.0, r.to.0, r.value)));
        }
    }
    sdk::close_reader(&mut reader)?;
    Ok(out)
}

fn delta(a: &[Span], b: &[Span]) -> (u64, u64) {
    let mut added = 0;
    let mut removed = 0;
    combine(a, b, |x, y, n| {
        if x == 0 && y != 0 {
            added += n
        } else if y == 0 && x != 0 {
            removed += n
        }
        0
    });
    (added, removed)
}

fn disagreement(a: &[Span], b: &[Span]) -> u64 {
    let mut diff = 0;
    combine(a, b, |x, y, n| {
        if x != y {
            diff += n
        }
        0
    });
    diff
}

fn suffix(old: &Path, new: &Path) -> io::Result<Option<usize>> {
    if !old.try_exists()? || !new.try_exists()? {
        return Ok(None);
    }
    let old = fs::read(old)?;
    let new = fs::read(new)?;
    Ok(new
        .strip_prefix(old.as_slice())
        .map(|s| s.split(|&b| b == b'\n').filter(|l| !l.is_empty()).count()))
}

fn check_history(
    old: &Path,
    new: &Path,
    state: &FeedState,
    members: &[Span],
    event: &mut Value,
) -> io::Result<()> {
    let t = state.receipt.stamp;
    let prior = if old.join("metadata.json").try_exists()? {
        dates(old, "first_seen.ipv4.v4")?
    } else {
        vec![]
    };
    let actual = dates(new, "first_seen.ipv4.v4")?;
    let expected = combine(&prior, members, |x, y, _| {
        if y == 0 {
            0
        } else if x == 0 {
            t
        } else {
            x
        }
    });
    assert_eq!(disagreement(&expected, &actual), 0, "first seen {new:?}");
    let (a, r) = delta(&prior, members);
    assert_eq!((a, r), (state.added, state.removed), "delta {new:?}");
    event["delta"] = json!([a, r]);
    if state.parent.is_none() {
        if let Some(minutes) = state.history.iter().max() {
            let recent = "recent_removed.ipv4.v4";
            let cutoff = t.saturating_sub((minutes * 60) as u32);
            let previous = if old.join(recent).try_exists()? {
                dates(old, recent)?
            } else {
                vec![]
            };
            let removed = combine(
                &prior,
                members,
                |x, y, _| if x != 0 && y == 0 { t } else { 0 },
            );
            let expected = combine(&previous, &removed, |x, y, _| {
                if y != 0 || x <= cutoff {
                    y
                } else {
                    x
                }
            });
            assert_eq!(
                disagreement(&expected, &dates(new, recent)?),
                0,
                "recent {new:?}"
            );
            event["recent_verified"] = true.into();
        }
    }
    Ok(())
}

fn go_dates(
    base: &Path,
    dir: &Path,
    new: &Path,
    members: &[Span],
    event: &mut Value,
) -> io::Result<()> {
    let mut skipped = 0;
    let mut cohorts = Cohorts::default();
    let stamp = fs::metadata(dir.join("latest"))?
        .modified()?
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_secs();
    let mut future = 0;
    for (t, path) in dated(base, &dir.join("new"), false, &mut skipped)? {
        if u64::from(t) > stamp {
            future += 1;
            continue;
        }
        cohorts.add_sorted(binary(&fs::read(path.0)?, t)?.0);
    }
    let (known, overlap) = cohorts.finish();
    let actual = dates(new, "first_seen.ipv4.v4")?;
    let mut diff = 0;
    let mut missing = 0;
    let shared = combine(members, &actual, |x, y, _| if x == 0 { 0 } else { y });
    combine(&known, &shared, |x, y, n| {
        if x == 0 && y != 0 {
            missing += n
        } else if x != 0 && y != 0 && x != y {
            diff += n
        }
        0
    });
    event["cohorts"] = json!({"different":diff,"uncovered":missing,"overlap":overlap,"skipped":skipped,"future":future,"shared":count(&shared)});
    Ok(())
}

fn derived(dir: &Path, state: &FeedState, merge: &Value) -> io::Result<Option<Vec<Span>>> {
    if let Some(parent) = &state.parent {
        let cutoff = state
            .receipt
            .stamp
            .saturating_sub((state.history[0] * 60) as u32);
        let recent = dates(&dir.join(parent), "recent_removed.ipv4.v4")?;
        return Ok(Some(combine(&current(dir, parent)?, &recent, |x, y, _| {
            u32::from(x > 0 || y > cutoff)
        })));
    }
    if merge["status"] != "ready" {
        return Ok(None);
    }
    let mut set = vec![];
    for key in ["included", "subtracted"] {
        for input in merge[key].as_array().ok_or_else(bad)? {
            let next = current(dir, input.as_str().ok_or_else(bad)?)?;
            set = combine(&set, &next, |x, y, _| {
                if key == "included" {
                    x.max(y)
                } else if y == 0 {
                    x
                } else {
                    0
                }
            });
        }
    }
    Ok(Some(set))
}

#[test]
#[ignore = "requires two private reference copies and a completed offline replay"]
fn verify_replay() -> io::Result<()> {
    let base = PathBuf::from(std::env::var_os("INGESTER_REPLAY").expect("private replay"))
        .canonicalize()?;
    let prior = PathBuf::from(std::env::var_os("INGESTER_PREVIOUS_GO").expect("old reference"))
        .canonicalize()?;
    let go = base.join("go");
    let before = base.join("before/data/feeds");
    let after = base.join("rust/data/feeds");
    let report: Value = files::read_json(&base.join("merges.json"))?;
    let mut out = File::create_new(base.join("comparison.jsonl"))?;
    for entry in fs::read_dir(&before)? {
        let entry = entry?;
        if entry.path().join("metadata.json").try_exists()? {
            assert!(
                after
                    .join(entry.file_name())
                    .join("metadata.json")
                    .is_file(),
                "lost {:?}",
                entry.path()
            );
        }
    }
    for entry in fs::read_dir(&after)? {
        let new = entry?.path();
        if !new.join("metadata.json").try_exists()? {
            continue;
        }
        let name = new.file_name().unwrap().to_str().unwrap();
        let old = before.join(name);
        let state: FeedState = files::read_json(&new.join("metadata.json"))?;
        let merge = &report["merges"][name];
        let kind = if state.parent.is_some() {
            "window"
        } else if !merge.is_null() {
            "merge"
        } else {
            "source"
        };
        let updated = !old.join("metadata.json").try_exists()?
            || files::read_json::<FeedState>(&old.join("metadata.json"))?.observations
                != state.observations;
        let mut event = json!({"name":name,"kind":kind,"updated":updated});
        let members = current(&after, name)?;
        assert_eq!(state.addresses, count(&members), "{name}");
        if updated {
            if state.parent.is_none() {
                for minutes in &state.history {
                    let child = after.join(format!("{name}_{}d", minutes / 1440));
                    let window: FeedState = files::read_json(&child.join("metadata.json"))?;
                    assert_eq!(window.parent.as_deref(), Some(name));
                    assert_eq!(
                        window.receipt,
                        windows::receipt(&state, *minutes),
                        "{child:?}"
                    );
                }
            }
            check_history(&old, &new, &state, &members, &mut event)?;
        } else {
            assert_eq!(
                coverage_difference(&members, &current(&before, name)?),
                0,
                "unchanged {name}"
            );
        }
        if updated || kind == "merge" {
            if let Some(expected) = derived(&after, &state, merge)? {
                assert_eq!(
                    coverage_difference(&members, &expected),
                    0,
                    "derived {name}"
                );
                event["derived_verified"] = true.into();
            }
        }
        let reference = go.join("lib").join(name);
        let previous = prior.join("lib").join(name);
        if reference.join("latest").try_exists()? {
            let latest = binary(&fs::read(reference.join("latest"))?, 1)?.0;
            event["difference"] = coverage_difference(&members, &latest).into();
            if previous.join("latest").try_exists()? {
                let initial = binary(&fs::read(previous.join("latest"))?, 1)?.0;
                event["go_delta"] = json!(delta(&initial, &latest));
                if old.join("metadata.json").try_exists()? {
                    event["baseline_difference"] =
                        coverage_difference(&initial, &current(&before, name)?).into();
                }
            }
            for key in ["changesets", "history"] {
                let file = format!("{key}.csv");
                event[key] = json!(suffix(&previous.join(&file), &reference.join(&file))?);
            }
            if updated {
                go_dates(&go, &reference, &new, &latest, &mut event)?;
            }
        }
        writeln!(out, "{event}")?;
    }
    Ok(())
}

#[test]
fn ignores_gaps_and_detects_replacements_across_the_address_space() {
    let a = [(1, 4, 1), (u32::MAX, u32::MAX, 2)];
    let b = [(2, 5, 1), (u32::MAX, u32::MAX, 3)];
    assert_eq!(delta(&a, &a), (0, 0));
    assert_eq!(delta(&a, &b), (1, 1));
    assert_eq!(disagreement(&a, &b), 3);
}
