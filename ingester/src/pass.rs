//! One sequential, fully accounted source pass; no retries or scheduler state.
use crate::{acquire, catalog::Catalog, fetch::Outcome, layout::Root, log, provider, store};
use std::io::Write;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub applied: usize,
    pub unchanged: usize,
    pub unavailable: usize,
    pub failed: usize,
    pub outside_scope: usize,
}
impl std::fmt::Display for Summary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Catalog pass: applied={}, unchanged={}, unavailable={}, failed={}, outside_scope={}",
            self.applied, self.unchanged, self.unavailable, self.failed, self.outside_scope
        )
    }
}
pub fn run(
    root: &mut Root,
    catalog: &Catalog,
    output: &mut impl Write,
    diagnostics: &mut impl Write,
) -> Summary {
    let mut summary = Summary::default();
    let mut session = acquire::Session::default();
    let mut needs_recovery = false;
    for (&feed, source) in &catalog.sources {
        let status;
        if needs_recovery {
            summary.unavailable += 1;
            status = "unavailable: pass stopped pending recovery";
        } else if provider::is_provider(source) {
            match provider::ingest(root, feed, source) {
                Ok(provider::Outcome::Applied(_)) => {
                    summary.applied += 1;
                    status = "applied: provider mapping";
                }
                Ok(provider::Outcome::Unchanged(_)) => {
                    summary.unchanged += 1;
                    status = "unchanged: provider mapping";
                }
                Ok(provider::Outcome::ClockDeferred(stamp)) => {
                    summary.unavailable += 1;
                    status = "unavailable: clock deferred";
                    log::line(
                        diagnostics,
                        format_args!("{}: retry after Unix second {stamp}", feed.as_str()),
                    );
                }
                Err(error) => {
                    needs_recovery = error.requires_recovery();
                    if matches!(
                        error,
                        provider::Error::Unavailable | provider::Error::Acquisition(_)
                    ) {
                        summary.unavailable += 1;
                        status = "unavailable: provider acquisition";
                    } else {
                        summary.failed += 1;
                        status = if needs_recovery {
                            "failed: provider requires recovery"
                        } else {
                            "failed: provider input rejected"
                        };
                    }
                    log::line(diagnostics, format_args!("{}: {error}", feed.as_str()));
                }
            }
        } else if let Err(error) = store::validate_source(source) {
            summary.failed += 1;
            status = "failed: source validation";
            log::line(diagnostics, format_args!("{}: {error}", feed.as_str()));
        } else {
            let prior = match store::state(root, feed) {
                Ok(prior) => prior,
                Err(error) => {
                    summary.failed += 1;
                    needs_recovery = true;
                    log::line(
                        output,
                        format_args!("{}: failed: state read", feed.as_str()),
                    );
                    log::line(diagnostics, format_args!("{}: {error}", feed.as_str()));
                    continue;
                }
            };
            match session.fetch(
                root,
                catalog,
                feed,
                source,
                prior.as_ref().map(|s| &s.receipt),
            ) {
                Ok(Outcome::Accepted { .. }) => {
                    let applied = store::apply(root, feed, source, diagnostics)
                        .and_then(|_| store::update_windows(root, feed, diagnostics));
                    match applied {
                        Ok(_) => {
                            summary.applied += 1;
                            status = "applied";
                        }
                        Err(error) => {
                            summary.failed += 1;
                            needs_recovery = !store::is_rejected(&error);
                            status = if needs_recovery {
                                "failed: application requires recovery"
                            } else {
                                "failed: input quarantined"
                            };
                            log::line(diagnostics, format_args!("{}: {error}", feed.as_str()));
                        }
                    }
                }
                Ok(Outcome::Unchanged) => {
                    summary.unchanged += 1;
                    status = "unchanged";
                }
                Ok(Outcome::ClockDeferred { previous_stamp }) => {
                    summary.unavailable += 1;
                    status = "unavailable: clock deferred";
                    log::line(
                        diagnostics,
                        format_args!(
                            "{}: retry after Unix second {previous_stamp}",
                            feed.as_str()
                        ),
                    );
                }
                Err(error) => {
                    let residue = root
                        .path()
                        .join("spool/inbox")
                        .join(feed.as_str())
                        .try_exists()
                        .unwrap_or(true);
                    let storage_failure = residue || error.requires_recovery();
                    if storage_failure {
                        summary.failed += 1;
                        needs_recovery = true;
                        status = "failed: acquisition requires recovery";
                    } else {
                        summary.unavailable += 1;
                        status = "unavailable: acquisition failed";
                    }
                    log::line(diagnostics, format_args!("{}: {error}", feed.as_str()));
                }
            }
        }
        log::line(output, format_args!("{}: {status}", feed.as_str()));
    }
    summary
}
