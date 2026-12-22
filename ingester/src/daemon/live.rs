//! Opt-in, bounded live validation on an isolated import clone.
use super::*;
use std::fs::File;

#[test]
#[ignore = "makes live requests, requires a private imported clone"]
fn scheduled_round() -> io::Result<()> {
    let dir =
        std::path::PathBuf::from(std::env::var_os("INGESTER_LIVE").expect("private directory"))
            .canonicalize()?;
    let round = std::env::var("INGESTER_ROUND").expect("initial or followup");
    assert!(matches!(round.as_str(), "initial" | "followup"));
    let path = dir.join("rust");
    assert_eq!(path.canonicalize()?, path);
    assert!(path.join("import.complete").is_file());
    let catalog = crate::catalog::load(&dir.join("config")).map_err(io::Error::other)?;
    let mut root = Root::open(&path)?;
    let output = File::create_new(dir.join(format!("{round}.json")))?;
    store::recover(&mut root, &catalog, &mut io::sink())?;
    let at = now()?;
    let mut jobs = schedule::load(&root, &catalog, at)?;
    let mut admitted = 0;
    let mut retry = false;
    let mut success = false;
    let mut selected = Vec::new();
    for (i, job) in jobs.iter().enumerate() {
        if job.provider || !job.due().is_some_and(|t| t <= at) {
            continue;
        }
        if round == "followup" {
            if !job.children.is_empty() || admitted >= 12 {
                continue;
            }
            let row = job.rows().next().unwrap().1;
            if matches!(row.status, Status::Failed | Status::Unavailable) {
                if retry {
                    continue;
                }
                retry = true;
            } else if matches!(row.status, Status::Applied | Status::Unchanged) {
                success = true;
            } else {
                continue;
            }
        }
        selected.push(i);
        admitted += 1;
    }
    assert!(admitted > 0 && (round == "initial" || success));
    let stop = AtomicBool::new(false);
    let status = path.join("run/status.json");
    let reporter = Reporter {
        path: &status,
        snapshot: Mutex::new(Snapshot::default()),
        monitor: Monitor::start(&root, "127.0.0.1:0".parse().unwrap())?,
        stop: &stop,
        done: AtomicBool::new(false),
    };
    let mut ids = selected.as_slice();
    while let Some(&first) = ids.first() {
        let n = ids
            .iter()
            .enumerate()
            .take_while(|(offset, i)| **i == first + offset && jobs[**i].children.is_empty())
            .count()
            .clamp(1, 4);
        let batch = &mut jobs[first..first + n];
        dispatch::run(&mut root, &catalog, batch, &reporter)?;
        reporter.report("running", batch)?;
        ids = &ids[n..];
    }
    compose(&mut root, &catalog, &jobs, &reporter)?;
    reporter.report("stopped", &jobs)?;
    serde_json::to_writer(output, &*reporter.snapshot.lock().unwrap())?;
    drop(reporter);
    drop(root);
    let mut root = Root::open(&path)?;
    store::recover(&mut root, &catalog, &mut io::sink())?;
    let restored = schedule::load(&root, &catalog, now()?)?;
    for i in selected {
        assert_eq!(jobs[i].name, restored[i].name);
        assert_eq!(
            serde_json::to_value(jobs[i].rows().collect::<Vec<_>>())?,
            serde_json::to_value(restored[i].rows().collect::<Vec<_>>())?
        );
    }
    Ok(())
}
