//! Offline replay only. Never fetch upstream or write to the reference tree.
use super::*;
use crate::{catalog, provider, store};

pub(super) fn run() -> Result<(), Box<dyn std::error::Error>> {
    let dir = PathBuf::from(std::env::var_os("INGESTER_REPLAY").ok_or("missing replay directory")?)
        .canonicalize()?;
    let input = dir.join("go").canonicalize()?;
    let output = dir.join("rust").canonicalize()?;
    if input != dir.join("go")
        || output != dir.join("rust")
        || !output.join("import.complete").is_file()
    {
        return Err("expected sibling snapshot and imported clone".into());
    }
    let catalog = catalog::load(&input.join("etc/config"))?;
    let mut root = Root::open(&output)?;
    let mut log = File::create_new(dir.join("replay.jsonl"))?;
    let mut diagnostics = File::create_new(dir.join("diagnostics"))?;
    let now = unix_now()?;
    store::recover(&mut root, &catalog, &mut diagnostics)?;
    let mut failures = crate::daemon::replay_failures(&root, &catalog, now)?;
    for (&feed, source) in &catalog.sources {
        let name = feed.as_str();
        let body = input.join("data").join(format!("{name}.source"));
        let previous = store::state(&root, feed)?;
        let cached = output
            .join("data/feeds")
            .join(name)
            .join(previous.as_ref().map_or("raw", store::FeedState::raw_file));
        let mut event = serde_json::json!({"feed":name});
        let status = if provider::is_provider(source) {
            "provider"
        } else if !body.try_exists()? {
            "missing"
        } else if !body.symlink_metadata()?.is_file() {
            "non_regular"
        } else if cached.try_exists()? && store::digest(&cached)? == store::digest(&body)? {
            "unchanged"
        } else {
            let modified = body
                .metadata()?
                .modified()?
                .duration_since(UNIX_EPOCH)?
                .as_secs();
            let latest = input.join("lib").join(name).join("latest");
            let has_latest = latest.try_exists()?;
            let stamp = if has_latest {
                latest
                    .metadata()?
                    .modified()?
                    .duration_since(UNIX_EPOCH)?
                    .as_secs()
            } else {
                modified
            };
            let fetcher = Fetcher::for_source(source)?;
            let previous = previous.as_ref().map(|s| &s.receipt);
            let prior = Prior::load(&root, feed, previous, fetcher.request_digest(""))?;
            event["go_stamp"] = has_latest.then_some(stamp).into();
            event["previous_stamp"] = previous.map(|r| r.stamp).into();
            event["replay_clock"] = now.into();
            event["raw_stamp"] = modified.into();
            let outcome = fetcher.accept_inner(
                &root,
                feed,
                prior,
                Acquired {
                    reader: File::open(body)?,
                    reader_error: Error::Io,
                    fetched_at: now,
                    last_modified: Some(if stamp == 0 { modified } else { stamp }),
                    started: Instant::now(),
                },
                || Ok(now),
                |_| Ok(()),
            );
            let outcome = match outcome {
                Err(Error::Timeout | Error::TooLarge) => {
                    event["status"] = "input_limit".into();
                    failures.entry(name.to_owned()).or_insert(now);
                    writeln!(log, "{event}")?;
                    continue;
                }
                other => other?,
            };
            match outcome {
                Outcome::Accepted { receipt, .. } => {
                    event["stamp"] = receipt.stamp.into();
                    match store::apply(&mut root, feed, source, &mut diagnostics) {
                        Ok(state) => {
                            store::update_windows(&mut root, feed, &mut diagnostics)?;
                            event["added"] = state.added.into();
                            event["removed"] = state.removed.into();
                            "applied"
                        }
                        Err(e) if store::is_rejected(&e) => {
                            failures.entry(name.to_owned()).or_insert(now);
                            "rejected"
                        }
                        Err(e) => return Err(e.into()),
                    }
                }
                Outcome::ClockDeferred { .. } => "deferred",
                Outcome::Unchanged => "unchanged",
            }
        };
        // An identical cached file alone gives no evidence of a successful retry.
        if status == "applied" {
            failures.remove(name);
        }
        event["status"] = status.into();
        writeln!(log, "{event}")?;
    }
    let report = store::refresh_merges(&mut root, &catalog, now, &failures)?;
    serde_json::to_writer(File::create_new(dir.join("merges.json"))?, &report)?;
    drop(root);
    let mut root = Root::open(&output)?;
    store::recover(&mut root, &catalog, &mut diagnostics)?;
    Ok(())
}
