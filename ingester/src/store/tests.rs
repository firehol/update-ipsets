use super::*;
use std::sync::atomic::{AtomicU64, Ordering};
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!(
            "st{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&p).unwrap();
        Self(p)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
fn feed() -> FeedName {
    FeedName::new("testfeed").unwrap()
}
fn config() -> Source {
    Source {
        url: None,
        frequency: Some(60),
        history: vec![1440, 10080],
        processor: vec![],
        ipv: Some("ipv4".into()),
    }
}
fn catalog() -> crate::catalog::Catalog {
    let mut c = crate::catalog::Catalog::default();
    c.sources.insert(feed(), config());
    c
}
fn enqueue(root: &Root, stamp: u32, body: &str) {
    let p = files::dir(&root.path().join("spool/inbox"), "testfeed").unwrap();
    files::atomic(&p.join("body"), body.as_bytes()).unwrap();
    files::json(
        &p.join("receipt.json"),
        &Receipt {
            hash: ledger::digest(&p.join("body")).unwrap().1,
            stamp,
            fetched_at: u64::from(stamp),
            last_modified: None,
        },
    )
    .unwrap();
}
fn run(root: &mut Root, stamp: u32, body: &str) -> FeedState {
    enqueue(root, stamp, body);
    let s = apply(root, feed(), &config(), &mut io::sink()).unwrap();
    update_windows(root, feed(), &mut io::sink()).unwrap();
    s
}
fn ranges(root: &Root, name: &str) -> Vec<(u32, u32)> {
    let r = ImmutableReader::open(
        root.path()
            .join("state/feeds")
            .join(name)
            .join("current.ipv4.v4"),
    )
    .unwrap();
    let mut s = r.named_feed_source_v4(name).unwrap();
    let mut out = vec![];
    while let Some(b) = s.next_batch().unwrap() {
        out.extend(b.iter().map(|r| (r.from.0, r.to.0)));
    }
    out
}
fn snapshot(root: &Root) -> BTreeMap<String, Vec<u8>> {
    let mut result = BTreeMap::new();
    for name in ["testfeed", "testfeed_1d", "testfeed_7d"] {
        for file in [
            "feed.json",
            "history.csv",
            "changesets.csv",
            "retention.csv",
        ] {
            result.insert(
                format!("{name}/{file}"),
                fs::read(root.path().join("state/feeds").join(name).join(file)).unwrap(),
            );
        }
        result.insert(
            format!("{name}/ranges"),
            format!("{:?}", ranges(root, name)).into_bytes(),
        );
        for file in ["first_seen.ipv4.v4", "recent_removed.ipv4.v4"] {
            let path = root.path().join("state/feeds").join(name).join(file);
            if !path.exists() {
                continue;
            }
            let mut reader = sdk::reader(&path).unwrap();
            let mut values = Vec::new();
            {
                let mut source = reader.direct_range_source_v4().unwrap();
                while let Some(batch) = source.next_batch().unwrap() {
                    values.extend(batch.iter().map(|r| (r.from.0, r.to.0, r.value)));
                }
            }
            result.insert(
                format!("{name}/{file}/values"),
                format!("{values:?}").into_bytes(),
            );
            result.insert(
                format!("{name}/{file}/metadata"),
                reader.metadata_json().unwrap().unwrap(),
            );
            sdk::close_reader(&mut reader).unwrap();
        }
        let mut central = sdk::reader(&root.path().join("state/central/ipv4.v4")).unwrap();
        let mut values = Vec::new();
        {
            let mut source = central.named_feed_source_v4(name).unwrap();
            while let Some(batch) = source.next_batch().unwrap() {
                values.extend(batch.iter().map(|r| (r.from.0, r.to.0)));
            }
        }
        result.insert(
            format!("central/{name}"),
            format!("{values:?}").into_bytes(),
        );
        result.insert(
            "central/metadata".into(),
            central.metadata_json().unwrap().unwrap(),
        );
        sdk::close_reader(&mut central).unwrap();
    }
    result
}
#[test]
fn updates_windows_and_unchanged_membership() {
    let f = Fixture::new();
    let mut root = Root::open(&f.0).unwrap();
    let first = run(&mut root, 200000, "1.0.0.1\n1.0.0.2\n");
    assert_eq!((first.addresses, first.added, first.removed), (2, 2, 0));
    let next = run(&mut root, 203600, "1.0.0.2\n1.0.0.3\n");
    assert_eq!((next.addresses, next.added, next.removed), (2, 1, 1));
    let mut first =
        sdk::reader(&root.path().join("state/feeds/testfeed/first_seen.ipv4.v4")).unwrap();
    let mut values = Vec::new();
    {
        let mut source = first.direct_range_source_v4().unwrap();
        while let Some(batch) = source.next_batch().unwrap() {
            values.extend(batch.iter().map(|r| (r.from.0, r.to.0, r.value)));
        }
    }
    sdk::close_reader(&mut first).unwrap();
    assert_eq!(
        values,
        vec![
            (0x01000002, 0x01000002, 200000),
            (0x01000003, 0x01000003, 203600)
        ]
    );
    let retention =
        fs::read_to_string(root.path().join("state/feeds/testfeed/retention.csv")).unwrap();
    assert_eq!(
        retention,
        "date_removed,date_added,hours,ips\n203600,200000,1,1\n"
    );
    assert_eq!(ranges(&root, "testfeed_1d"), vec![(0x01000001, 0x01000003)]);
    let same = run(&mut root, 207200, "1.0.0.2\n1.0.0.3\n# changed body\n");
    assert_eq!((same.added, same.removed), (0, 0));
    run(&mut root, 293600, "1.0.0.2\n1.0.0.3\n");
    assert_eq!(ranges(&root, "testfeed_1d"), vec![(0x01000002, 0x01000003)]);
    assert_eq!(ranges(&root, "testfeed_7d"), vec![(0x01000001, 0x01000003)]);
    assert!(!root.path().join("spool/inbox/testfeed").exists());
    let before = snapshot(&root);
    recover(&mut root, &catalog(), &mut io::sink()).unwrap();
    assert_eq!(before, snapshot(&root));
}
#[test]
#[ignore = "subprocess crash helper"]
fn crash_helper() {
    let p = std::env::var_os("INGESTER_TEST_ROOT").unwrap();
    let mut root = Root::open(Path::new(&p)).unwrap();
    recover(&mut root, &catalog(), &mut io::sink()).unwrap();
}
#[test]
fn process_crashes_replay_without_duplicate_history() {
    let initial = (1..40)
        .step_by(2)
        .map(|n| format!("1.0.0.{n}\n"))
        .collect::<String>();
    let baseline = Fixture::new();
    let mut root = Root::open(&baseline.0).unwrap();
    run(&mut root, 200000, &initial);
    run(&mut root, 203600, "1.0.0.3\n1.0.0.5\n");
    let expected = snapshot(&root);
    for point in [
        "intent.pending",
        "current",
        "removal_journal",
        "first_seen",
        "ledger.retention.csv.partial",
        "ledgers",
        "recent",
        "central",
        "feed_state",
        "done",
        "cleanup.body",
        "cleanup.receipt",
        "window",
    ] {
        let f = Fixture::new();
        let mut root = Root::open(&f.0).unwrap();
        run(&mut root, 200000, &initial);
        enqueue(&root, 203600, "1.0.0.3\n1.0.0.5\n");
        drop(root);
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "store::tests::crash_helper"])
            .env("INGESTER_TEST_ROOT", &f.0)
            .env("INGESTER_TEST_CRASH_AT", point)
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(86), "{point}");
        let mut root = Root::open(&f.0).unwrap();
        recover(&mut root, &catalog(), &mut io::sink()).unwrap_or_else(|e| panic!("{point}: {e}"));
        assert_eq!(expected, snapshot(&root), "{point}");
        recover(&mut root, &catalog(), &mut io::sink()).unwrap();
        assert_eq!(expected, snapshot(&root), "second recovery {point}");
    }
}

#[test]
fn configured_window_collision_is_rejected() {
    let mut c = catalog();
    c.sources
        .insert(FeedName::new("testfeed_1d").unwrap(), config());
    assert!(validate_namespace(&c).is_err());
}

#[test]
#[ignore = "explicit downloaded-body parity check"]
fn downloaded_body_matches_c() {
    use std::io::{BufRead, BufReader};
    let directory = PathBuf::from(std::env::var_os("INGESTER_PARITY_ROOT").unwrap());
    let root = Root::open(&directory).unwrap();
    let catalog =
        crate::catalog::load(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../configs/firehol"))
            .unwrap();
    for name in ["dshield", "feodo"] {
        let source = &catalog.sources[&FeedName::new(name).unwrap()];
        let pipeline = crate::extract::Pipeline::new(&source.processor).unwrap();
        let raw = File::open(root.path().join("spool/cache").join(name).join("body")).unwrap();
        let input = root.path().join(format!("{name}.oracle-input"));
        let mut output = File::create(&input).unwrap();
        for (index, line) in BufReader::new(raw).split(b'\n').enumerate() {
            let line = line.unwrap();
            let line = pipeline.line(&line, index == 0);
            output.write_all(&line).unwrap();
            output.write_all(b"\n").unwrap();
        }
        drop(output);
        let oracle = std::process::Command::new("/usr/bin/iprange")
            .arg(&input)
            .output()
            .unwrap();
        assert!(
            oracle.status.success(),
            "{}",
            String::from_utf8_lossy(&oracle.stderr)
        );
        let mut expected = Vec::new();
        let parser = Parser::new(
            BufReader::new(oracle.stdout.as_slice()),
            &[],
            FeedName::new(name).unwrap(),
            io::sink(),
        )
        .unwrap();
        for r in parser {
            let r = r.unwrap();
            expected.push((r.from, r.to));
        }
        // C emits CIDRs; join adjacent intervals to compare set identity.
        let mut normalized: Vec<(u32, u32)> = Vec::new();
        for (from, to) in expected {
            if let Some(last) = normalized.last_mut() {
                if last.1.checked_add(1) == Some(from) {
                    last.1 = to;
                    continue;
                }
            }
            normalized.push((from, to));
        }
        assert_eq!(ranges(&root, name), normalized, "{name}");
        println!(
            "{name}: {} normalized intervals equal C oracle",
            normalized.len()
        );
    }
}

#[test]
#[ignore = "explicit repeated-refresh resource measurement"]
fn measure_reclamation() {
    let reclaim = std::env::var("INGESTER_MEASURE_RECLAIM").as_deref() == Ok("1");
    let f = Fixture::new();
    let path = f.0.join("growth.v4");
    sdk::ensure_live(&path, ValueKind::Direct, ValueTag::FIRST_SEEN).unwrap();
    let mut writer = sdk::writer(&path).unwrap();
    let mut sizes = Vec::new();
    for i in 0..32 {
        let mut workflow = writer
            .begin_first_seen_refresh(200000 + i, &sdk::cancellation())
            .unwrap();
        workflow
            .add_ranges_v4_slice(&[AddressRange {
                from: Ipv4Key(100 + i % 2),
                to: Ipv4Key(200 + i % 2),
            }])
            .unwrap();
        let metadata = format!("{{\"stamp\":{}}}", 200000 + i);
        let finished = workflow.finish_input().unwrap();
        if !sdk::finish(finished, metadata.as_bytes()).unwrap() {
            sdk::metadata(&mut writer, metadata.as_bytes()).unwrap();
        }
        if reclaim {
            match writer.reclaim(256, 262144, &sdk::cancellation()).unwrap() {
                ReclaimResult::NoChange => {}
                ReclaimResult::Commit { commit, .. } => sdk::committed(commit).unwrap(),
            }
        }
        sizes.push(fs::metadata(&path).unwrap().len());
    }
    assert_eq!(writer.close().unwrap().outcome, CloseOutcome::Closed);
    println!("reclaim={reclaim} refreshes=32 sizes_bytes={sizes:?}");
}
