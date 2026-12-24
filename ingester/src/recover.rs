//! Replay accepted updates and complete interrupted cleanup.
use super::*;

/// Replay accepted work and bring configured parent windows up to date.
pub fn recover(
    root: &mut Root,
    catalog: &crate::catalog::Catalog,
    diagnostics: &mut impl Write,
) -> io::Result<()> {
    recover_reporting(root, catalog, diagnostics, |_, _| {})
}
pub(crate) fn recover_reporting(
    root: &mut Root,
    catalog: &crate::catalog::Catalog,
    diagnostics: &mut impl Write,
    mut rejected: impl FnMut(FeedName, bool),
) -> io::Result<()> {
    validate_namespace(catalog)?;
    crate::acquire::recover_artifacts(root)?;
    crate::provider::recover(root)?;
    batch::recover(root, diagnostics)?;
    let feeds = root.path().join("data/feeds");
    if feeds.try_exists()? {
        for feed in names(&feeds)? {
            let apply = feeds.join(feed.as_str()).join("apply");
            if !apply.try_exists()? {
                continue;
            }
            let paths = Paths::new(root, feed)?;
            if apply.join("rejected.json").try_exists()? {
                let reason = rejection::finish(&paths)?;
                rejected(feed, rejection::is_html(&reason));
                crate::log::line(
                    diagnostics,
                    format_args!("{}: rejected input retained", feed.as_str()),
                );
            } else if apply.join("done.json").try_exists()? {
                cleanup(&paths)?;
            } else if apply.join("intent.json").try_exists()? {
                let intent = files::read_json(&apply.join("intent.json"))?;
                report_replay(
                    apply_intent(root, &paths, &intent, diagnostics),
                    feed,
                    diagnostics,
                    &mut rejected,
                )?;
            } else {
                let entries = fs::read_dir(&apply)?.collect::<io::Result<Vec<_>>>()?;
                if entries.iter().any(|e| {
                    e.file_name() != "intent.pending" || !e.file_type().is_ok_and(|t| t.is_file())
                }) {
                    return Err(io::Error::other(
                        "apply directory lacks an ownership journal",
                    ));
                }
                // No mutation starts before the initial intent rename is durable.
                files::remove(&apply.join("intent.pending"))?;
                fs::remove_dir(&apply)?;
                crate::layout::sync_dir(&paths.dir)?;
            }
        }
    }
    let inbox = root.path().join("spool/inbox");
    for feed in names(&inbox)? {
        let source = catalog
            .sources
            .get(&feed)
            .ok_or_else(|| io::Error::other("pending feed is absent from catalog"))?;
        report_replay(
            apply(root, feed, source, diagnostics),
            feed,
            diagnostics,
            &mut rejected,
        )?;
    }
    if feeds.try_exists()? {
        for feed in names(&feeds)? {
            windows::build(root, feed, diagnostics)?;
        }
    }
    // Only known incomplete HTTP staging files belong to this recovery step.
    let staging = root.path().join("spool/fetch");
    for feed in names(&staging)? {
        let path = staging.join(feed.as_str());
        for name in ["body", "receipt.json"] {
            files::remove(&path.join(name))?;
        }
        fs::remove_dir(&path)?;
        crate::layout::sync_dir(&staging)?;
    }
    Ok(())
}
fn report_replay(
    result: io::Result<FeedState>,
    feed: FeedName,
    diagnostics: &mut impl Write,
    rejected: &mut impl FnMut(FeedName, bool),
) -> io::Result<()> {
    match result {
        Ok(_) => Ok(()),
        Err(error) if is_rejected(&error) => {
            rejected(feed, rejected_html(&error));
            crate::log::line(diagnostics, format_args!("{}: {error}", feed.as_str()));
            Ok(())
        }
        Err(error) => Err(error),
    }
}
