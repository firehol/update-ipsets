#![forbid(unsafe_code)]
use iprange_livedb::FeedName;
use std::{env, ffi::OsString, io, path::Path, process::ExitCode};
use update_ipsets_ingester::{
    acquire, catalog, fetch::Outcome, layout::Root, log, provider, store,
};
const USAGE: &str = "Usage: update-ipsets-ingester import-history --config <directory> --root <new-directory> --from <private-copy>\n       update-ipsets-ingester check-catalog --config <directory>\n       update-ipsets-ingester catalog-pass --config <directory> --root <directory>\n       update-ipsets-ingester ingest-once --config <directory> --root <directory> --feed <name>\n       update-ipsets-ingester recover --config <directory> --root <directory>\n       update-ipsets-ingester daemon --config <directory> --root <directory> [--status-bind <loopback:port|off>]\n       update-ipsets-ingester api --root <directory> --bind <loopback:port>";
fn main() -> ExitCode {
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    if args.len() == 1 && (args[0] == "--help" || args[0] == "-h") {
        log::line(&mut io::stdout().lock(), format_args!("{USAGE}"));
        return ExitCode::SUCCESS;
    }
    if args.first().is_some_and(|a| a == "api") {
        if args.len() != 5 || args[1] != "--root" || args[3] != "--bind" || args[2].is_empty() {
            return ExitCode::from(2);
        }
        return match api(&args) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                log::line(
                    &mut io::stderr().lock(),
                    format_args!("API startup failed: {error}"),
                );
                ExitCode::FAILURE
            }
        };
    }
    if args.first().is_some_and(|a| a == "daemon") {
        if !matches!(args.len(), 5 | 7)
            || args[1] != "--config"
            || args[3] != "--root"
            || (args.len() == 7 && args[5] != "--status-bind")
            || args.iter().any(|a| a.is_empty())
        {
            return ExitCode::from(2);
        }
        return if daemon(&args).is_ok() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    let valid = (args.len() == 3 && args[0] == "check-catalog" && args[1] == "--config")
        || (args.len() == 7
            && args[0] == "import-history"
            && args[1] == "--config"
            && args[3] == "--root"
            && args[5] == "--from")
        || (args.len() == 5
            && (args[0] == "recover" || args[0] == "catalog-pass")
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
    if args[0] == "import-history" {
        let n = store::import_history(&catalog, Path::new(&args[6]), Path::new(&args[4]))?;
        return Ok(format!("Imported {n} feeds. See import.json"));
    }
    let selected = if args[0] == "ingest-once" {
        let name = args[6].to_str().ok_or("feed name must be UTF-8")?;
        let feed = FeedName::new(name).map_err(io::Error::other)?;
        let source = catalog
            .sources
            .get(&feed)
            .ok_or("feed not found in catalog")?;
        if provider::is_provider(source) {
            provider::validate(source)?;
        } else {
            store::validate_source(source)?;
        }
        Some((feed, source))
    } else {
        None
    };
    store::validate_namespace(&catalog)?;
    let mut root = Root::open(Path::new(&args[4]))?;
    let mut diagnostics = io::stderr().lock();
    store::recover(&mut root, &catalog, &mut diagnostics)?;
    if args[0] == "catalog-pass" {
        let summary = update_ipsets_ingester::pass::run(
            &mut root,
            &catalog,
            &mut io::stdout().lock(),
            &mut diagnostics,
        );
        if summary.failed > 0 || summary.unavailable > 0 {
            return Err(summary.to_string().into());
        }
        return Ok(summary.to_string());
    }
    let Some((feed, source)) = selected else {
        return Ok("Recovery complete".into());
    };
    if provider::is_provider(source) {
        return match provider::ingest(&mut root, feed, source)? {
            provider::Outcome::Applied(m) => Ok(format!(
                "Applied provider {}: stamp={}, ipv4={}, ipv6={}",
                feed.as_str(),
                m.stamp,
                m.ipv4,
                m.ipv6
            )),
            provider::Outcome::Unchanged(_) => Ok(format!("Unchanged provider: {}", feed.as_str())),
            provider::Outcome::ClockDeferred(stamp) => Err(format!(
                "Clock deferred {}: retry after Unix second {stamp}",
                feed.as_str()
            )
            .into()),
        };
    }
    let previous = store::state(&root, feed)?;
    match acquire::Session::default().fetch(
        &mut root,
        &catalog,
        feed,
        source,
        previous.as_ref().map(|s| &s.receipt),
    )? {
        Outcome::Accepted { .. } => {
            let state = store::apply(&mut root, feed, source, &mut diagnostics)?;
            store::update_windows(&mut root, feed, &mut diagnostics)?;
            Ok(format!(
                "Applied {}: stamp={}, addresses={}, added={}, removed={}, filtered_zero={}, filtered_full_space={}",
                feed.as_str(),
                state.receipt.stamp,
                state.addresses,
                state.added,
                state.removed,
                state.filtered.zero,
                state.filtered.full_space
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

fn shutdown_flag() -> io::Result<std::sync::Arc<std::sync::atomic::AtomicBool>> {
    use signal_hook::{
        consts::{SIGINT, SIGTERM},
        flag,
    };
    use std::sync::{atomic::AtomicBool, Arc};
    let stop = Arc::new(AtomicBool::new(false));
    for signal in [SIGINT, SIGTERM] {
        flag::register(signal, stop.clone())?;
    }
    Ok(stop)
}

fn api(args: &[OsString]) -> Result<(), Box<dyn std::error::Error>> {
    let bind = args[4].to_str().ok_or("invalid address")?.parse()?;
    let stop = shutdown_flag()?;
    let server = update_ipsets_ingester::daemon::StatusServer::start(Path::new(&args[2]), bind)?;
    log::line(
        &mut io::stdout().lock(),
        format_args!("{}", server.address()),
    );
    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    Ok(())
}

fn daemon(args: &[OsString]) -> Result<(), Box<dyn std::error::Error>> {
    let bind: Option<std::net::SocketAddr> = match args.get(6) {
        Some(addr) if addr == "off" => None,
        Some(addr) => Some(addr.to_str().ok_or("invalid address")?.parse()?),
        None => Some("127.0.0.1:0".parse()?),
    };
    if bind.is_some_and(|addr| !addr.ip().is_loopback()) {
        return Err("loopback required".into());
    }
    let stop = shutdown_flag()?;
    let mut root = Root::open(Path::new(&args[4]))?;
    let catalog = (|| -> Result<_, Box<dyn std::error::Error>> {
        let catalog = catalog::load(Path::new(&args[2]))?;
        store::validate_namespace(&catalog)?;
        Ok(catalog)
    })();
    let catalog = match catalog {
        Ok(catalog) => catalog,
        Err(error) => {
            update_ipsets_ingester::daemon::configuration_failed(&root)?;
            return Err(error);
        }
    };
    update_ipsets_ingester::daemon::run(&mut root, &catalog, bind, stop)?;
    Ok(())
}
