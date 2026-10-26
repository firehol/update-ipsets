#![forbid(unsafe_code)]
use iprange_livedb::FeedName;
use std::{env, ffi::OsString, io, path::Path, process::ExitCode};
use update_ipsets_ingester::{
    catalog,
    fetch::{Fetcher, Outcome},
    layout::Root,
    log, store,
};
const USAGE: &str = "Usage: update-ipsets-ingester check-catalog --config <directory>\n       update-ipsets-ingester ingest-once --config <directory> --root <directory> --feed <name>\n       update-ipsets-ingester recover --config <directory> --root <directory>";
fn main() -> ExitCode {
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    if args.len() == 1 && (args[0] == "--help" || args[0] == "-h") {
        log::line(&mut io::stdout().lock(), format_args!("{USAGE}"));
        return ExitCode::SUCCESS;
    }
    let valid = (args.len() == 3 && args[0] == "check-catalog" && args[1] == "--config")
        || (args.len() == 5
            && args[0] == "recover"
            && args[1] == "--config"
            && args[3] == "--root")
        || (args.len() == 7
            && args[0] == "ingest-once"
            && args[1] == "--config"
            && args[3] == "--root"
            && args[5] == "--feed");
    if !valid || args.iter().any(|a| a.is_empty()) {
        log::line(&mut io::stderr().lock(), format_args!("{USAGE}"));
        return ExitCode::from(2);
    }
    match run(&args) {
        Ok(message) => {
            log::line(&mut io::stdout().lock(), format_args!("{message}"));
            ExitCode::SUCCESS
        }
        Err(e) => {
            log::line(&mut io::stderr().lock(), format_args!("Error: {e}"));
            ExitCode::FAILURE
        }
    }
}
fn run(args: &[OsString]) -> Result<String, Box<dyn std::error::Error>> {
    let catalog = catalog::load(Path::new(&args[2]))?;
    if args[0] == "check-catalog" {
        return Ok(format!(
            "Catalog valid: {} sources, {} merges",
            catalog.sources.len(),
            catalog.merges.len()
        ));
    }
    let selected = if args[0] == "ingest-once" {
        let name = args[6].to_str().ok_or("feed name must be UTF-8")?;
        let feed = FeedName::new(name).map_err(io::Error::other)?;
        let source = catalog
            .sources
            .get(&feed)
            .ok_or("feed not found in catalog")?;
        store::validate_source(source)?;
        let url = source
            .url
            .as_deref()
            .ok_or("M1 requires a downloadable source URL")?;
        Some((feed, source, url))
    } else {
        None
    };
    store::validate_namespace(&catalog)?;
    let mut root = Root::open(Path::new(&args[4]))?;
    let mut diagnostics = io::stderr().lock();
    store::recover(&mut root, &catalog, &mut diagnostics)?;
    let Some((feed, source, url)) = selected else {
        return Ok("Recovery complete".into());
    };
    let previous = store::state(&root, feed)?;
    match Fetcher::new().fetch(&mut root, feed, url, previous.as_ref().map(|s| &s.receipt))? {
        Outcome::Accepted { .. } => {
            let state = store::apply(&mut root, feed, source, &mut diagnostics)?;
            store::update_windows(&mut root, feed, &mut diagnostics)?;
            Ok(format!(
                "Applied {}: stamp={}, addresses={}, added={}, removed={}",
                feed.as_str(),
                state.receipt.stamp,
                state.addresses,
                state.added,
                state.removed
            ))
        }
        Outcome::Unchanged => Ok(format!("Unchanged: {}", feed.as_str())),
        Outcome::ClockDeferred { previous_stamp } => Err(format!(
            "Clock deferred {}: retry after Unix second {}",
            feed.as_str(),
            previous_stamp
        )
        .into()),
    }
}
