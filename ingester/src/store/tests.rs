use super::*;
use std::sync::atomic::{AtomicU64, Ordering};
pub(super) struct Fixture(pub(super) PathBuf);
impl Fixture {
    pub(super) fn new() -> Self {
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
        ..Source::default()
    }
}
#[test]
fn recovery_intents_preserve_arguments_and_accept_m1_names() {
    let legacy = serde_json::json!({
        "id": {"feed": "testfeed", "stamp": 1, "hash": "test"},
        "receipt": {"hash": "test", "stamp": 1, "fetched_at": 1, "last_modified": null},
        "processors": ["remove_comments"], "history": [], "parent": null
    });
    let mut intent: Intent = serde_json::from_value(legacy).unwrap();
    assert_eq!(intent.id.policy_version, 0);
    assert_eq!(intent.processors[0].name, "remove_comments");
    assert!(intent.processors[0].args.is_empty());
    intent.processors = vec![ProcessorStep {
        name: "regex".into(),
        args: BTreeMap::from([("pattern".into(), "a\\d+\n(b)".into())]),
    }];
    let saved = serde_json::to_vec(&intent).unwrap();
    let restored: Intent = serde_json::from_slice(&saved).unwrap();
    assert_eq!(restored.processors, intent.processors);
    let mut malformed = serde_json::to_value(&intent).unwrap();
    malformed["processors"][0]["args"]["pattern"] = serde_json::json!(42);
    assert!(serde_json::from_value::<Intent>(malformed).is_err());
}
#[test]
fn legacy_pending_updates_keep_their_original_policy() {
    for (body, expected) in [
        ("0.0.0.0\n", vec![(0, 0)]),
        ("0.0.0.0/1\n128.0.0.0/1\n", vec![(0, u32::MAX)]),
    ] {
        for checkpoint in [None, Some("current"), Some("first_seen")] {
            let fixture = Fixture::new();
            let mut root = Root::open(&fixture.0).unwrap();
            enqueue(&root, 200000, body);
            let paths = Paths::new(&root, feed()).unwrap();
            let receipt: Receipt = files::read_json(&paths.inbox.join("receipt.json")).unwrap();
            let legacy = serde_json::json!({
                "id": {"feed": "testfeed", "stamp": receipt.stamp, "hash": receipt.hash},
                "receipt": receipt, "processors": ["remove_comments"],
                "history": [], "parent": null
            });
            files::json(&paths.apply.join("intent.json"), &legacy).unwrap();
            if let Some(point) = checkpoint {
                drop(root);
                let status = std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--ignored", "--exact", "store::tests::crash_helper"])
                    .env("INGESTER_TEST_ROOT", &fixture.0)
                    .env("INGESTER_TEST_CRASH_AT", point)
                    .status()
                    .unwrap();
                assert_eq!(status.code(), Some(86));
                root = Root::open(&fixture.0).unwrap();
                // Reproduce an M1 journal, which predates these fields.
                let journal_path = paths.apply.join("journal.json");
                if journal_path.exists() {
                    let mut journal: serde_json::Value = files::read_json(&journal_path).unwrap();
                    journal["id"]
                        .as_object_mut()
                        .unwrap()
                        .remove("policy_version");
                    let state = journal["state"].as_object_mut().unwrap();
                    state.remove("policy_version");
                    state.remove("filtered");
                    files::json(&journal_path, &journal).unwrap();
                }
                files::remove(&paths.apply.join("filter.json")).unwrap();
            }
            recover(&mut root, &catalog(), &mut io::sink()).unwrap();
            assert_eq!(ranges(&root, "testfeed"), expected);
            let state = state(&root, feed()).unwrap().unwrap();
            assert_eq!(state.policy_version, 0);
            let accepted = crate::fetch::Fetcher::for_source(&config())
                .unwrap()
                .accept(&mut root, feed(), body.as_bytes(), Some(&state.receipt))
                .unwrap();
            assert_eq!(accepted, crate::fetch::Outcome::Unchanged);
            assert!(!paths.inbox.exists());
            assert_eq!(state.filtered, FilterCounts::default());
            let saved_state = fs::read(paths.dir.join("metadata.json")).unwrap();
            let saved_history = fs::read(paths.dir.join("history.csv")).unwrap();
            recover(&mut root, &catalog(), &mut io::sink()).unwrap();
            assert_eq!(
                fs::read(paths.dir.join("metadata.json")).unwrap(),
                saved_state
            );
            assert_eq!(
                fs::read(paths.dir.join("history.csv")).unwrap(),
                saved_history
            );
            assert_eq!(ranges(&root, "testfeed"), expected);
        }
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
        root.path().join("data/feeds").join(name).join(
            state(root, FeedName::new(name).unwrap())
                .unwrap()
                .unwrap()
                .current_file(),
        ),
    )
    .unwrap();
    let mut s = r.named_feed_source_v4(name).unwrap();
    let mut out = vec![];
    while let Some(b) = s.next_batch().unwrap() {
        out.extend(b.iter().map(|r| (r.from.0, r.to.0)));
    }
    out
}
fn assert_central(root: &Root) {
    let mut reader = sdk::reader(&root.path().join("data/central/ipv4.v4")).unwrap();
    let ids: BTreeMap<String, Identity> =
        serde_json::from_slice(&reader.metadata_json().unwrap().unwrap()).unwrap();
    for name in ["testfeed", "testfeed_1d", "testfeed_7d"] {
        let feed = FeedName::new(name).unwrap();
        assert_eq!(
            ids[name],
            Identity::from_state(feed, &state(root, feed).unwrap().unwrap())
        );
        let mut source = reader.named_feed_source_v4(name).unwrap();
        let mut actual = vec![];
        while let Some(batch) = source.next_batch().unwrap() {
            actual.extend(batch.iter().map(|r| (r.from.0, r.to.0)));
        }
        assert_eq!(actual, ranges(root, name), "{name}");
    }
    sdk::close_reader(&mut reader).unwrap();
}

#[test]
fn central_import_empty_and_ipv4_endpoints() {
    let tmp = Fixture::new();
    let base = tmp.0.join("legacy");
    let lib = base.join("lib/testfeed");
    fs::create_dir_all(&lib).unwrap();
    fs::write(lib.join("latest"), []).unwrap();
    File::open(lib.join("latest"))
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(200000))
        .unwrap();
    let out = tmp.0.join("new");
    assert_eq!(import_history(&catalog(), &base, &out).unwrap(), 3);
    let mut root = Root::open(&out).unwrap();
    assert_central(&root);
    for (stamp, body) in [
        (200001, "0.0.0.0\n255.255.255.255\n"),
        (200002, "1.2.3.4\n"),
    ] {
        run(&mut root, stamp, body);
        assert_central(&root);
    }
}
fn snapshot(root: &Root) -> BTreeMap<String, Vec<u8>> {
    let mut result = BTreeMap::new();
    for name in ["testfeed", "testfeed_1d", "testfeed_7d"] {
        for file in [
            "metadata.json",
            "history.csv",
            "changesets.csv",
            "retention.csv",
        ] {
            result.insert(
                format!("{name}/{file}"),
                fs::read(root.path().join("data/feeds").join(name).join(file)).unwrap(),
            );
        }
        result.insert(
            format!("{name}/ranges"),
            format!("{:?}", ranges(root, name)).into_bytes(),
        );
        for file in ["first_seen.ipv4.v4", "recent_removed.ipv4.v4"] {
            let path = root.path().join("data/feeds").join(name).join(file);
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
        let mut central = sdk::reader(&root.path().join("data/central/ipv4.v4")).unwrap();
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
        sdk::reader(&root.path().join("data/feeds/testfeed/first_seen.ipv4.v4")).unwrap();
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
        fs::read_to_string(root.path().join("data/feeds/testfeed/retention.csv")).unwrap();
    assert_eq!(
        retention,
        "date_removed,date_added,hours,ips\n203600,200000,1,1\n"
    );
    assert_eq!(ranges(&root, "testfeed_1d"), vec![(0x01000001, 0x01000003)]);
    let same = run(&mut root, 207200, "1.0.0.2\n1.0.0.3\n# changed body\n");
    assert_eq!((same.added, same.removed), (0, 0));
    assert_central(&root);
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
    let mut catalog = catalog();
    if std::env::var_os("INGESTER_TEST_REJECT").is_some() {
        catalog.sources.insert(feed(), rejection_config());
    }
    recover(&mut root, &catalog, &mut io::sink()).unwrap();
}
#[test]
fn process_crashes_replay_without_duplicate_history() {
    let initial = (1..1202u32)
        .step_by(2)
        .map(|n| format!("{}\n", std::net::Ipv4Addr::from(0x01000000u32 + n)))
        .collect::<String>();
    let baseline = Fixture::new();
    let mut root = Root::open(&baseline.0).unwrap();
    run(&mut root, 200000, &initial);
    let retention_len = |root: &Root| {
        fs::metadata(root.path().join("data/feeds/testfeed/retention.csv"))
            .unwrap()
            .len()
    };
    let before = retention_len(&root);
    run(&mut root, 203600, "1.0.0.3\n1.0.0.5\n");
    let complete = retention_len(&root);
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
        "raw",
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
        let mut visible = FeedSnapshot::open(root.path(), feed()).unwrap().unwrap();
        let advanced = matches!(
            point,
            "feed_state" | "done" | "cleanup.body" | "cleanup.receipt" | "window"
        );
        assert_eq!(
            visible.metadata.receipt.stamp,
            if advanced { 203600 } else { 200000 },
            "{point}"
        );
        let mut raw = String::new();
        std::io::Read::read_to_string(visible.raw.as_mut().unwrap(), &mut raw).unwrap();
        assert_eq!(
            raw,
            if advanced {
                "1.0.0.3\n1.0.0.5\n"
            } else {
                initial.as_str()
            },
            "{point}"
        );
        let mut retention = Vec::new();
        std::io::Read::read_to_end(
            visible.ledgers.get_mut("retention.csv").unwrap(),
            &mut retention,
        )
        .unwrap();
        assert_eq!(
            retention.len() as u64,
            if advanced { complete } else { before },
            "{point}"
        );
        if point == "ledger.retention.csv.partial" {
            let partial = retention_len(&root);
            assert!(
                before < partial && partial < complete,
                "{before} < {partial} < {complete}"
            );
        }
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
    use std::io::BufReader;
    let directory = PathBuf::from(std::env::var_os("INGESTER_PARITY_ROOT").unwrap());
    let root = Root::open(&directory).unwrap();
    let catalog =
        crate::catalog::load(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../configs/firehol"))
            .unwrap();
    for name in ["dshield", "feodo"] {
        let source = &catalog.sources[&FeedName::new(name).unwrap()];
        let pipeline = crate::extract::Pipeline::new(&source.processor).unwrap();
        let raw = FeedSnapshot::open(root.path(), FeedName::new(name).unwrap())
            .unwrap()
            .unwrap()
            .raw
            .unwrap();
        let input = root.path().join(format!("{name}.oracle-input"));
        let mut output = File::create(&input).unwrap();
        io::copy(&mut pipeline.reader(BufReader::new(raw)), &mut output).unwrap();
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

#[test]
fn output_policy_filters_normalized_sources_and_windows() {
    let f = Fixture::new();
    let mut root = Root::open(&f.0).unwrap();
    let a = run(&mut root, 200000, "0.0.0.0\n1.0.0.5\n");
    assert_eq!(
        (a.addresses, a.filtered.zero, a.filtered.full_space),
        (1, 1, 0)
    );
    let b = run(&mut root, 203600, "0.0.0.0/1\n");
    assert_eq!(b.addresses, 1 << 31);
    assert_eq!(b.filtered, FilterCounts::default());
    let c = run(&mut root, 207200, "128.0.0.0/1\n");
    assert_eq!(c.addresses, 1 << 31);
    let window = state(&root, FeedName::new("testfeed_1d").unwrap())
        .unwrap()
        .unwrap();
    assert_eq!((window.addresses, window.filtered.full_space), (0, 1));
    assert!(ranges(&root, "testfeed_1d").is_empty());
    let d = run(&mut root, 210800, "0.0.0.0/1\n128.0.0.0/1\n");
    assert_eq!((d.addresses, d.filtered.full_space), (0, 1));
}

#[test]
fn policy_counts_survive_process_exit_before_publication() {
    let f = Fixture::new();
    let mut root = Root::open(&f.0).unwrap();
    run(&mut root, 200000, "1.0.0.1\n");
    enqueue(&root, 203600, "0.0.0.0/1\n128.0.0.0/1\n");
    drop(root);
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "store::tests::crash_helper"])
        .env("INGESTER_TEST_ROOT", &f.0)
        .env("INGESTER_TEST_CRASH_AT", "filter.counts")
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(86));
    let mut root = Root::open(&f.0).unwrap();
    recover(&mut root, &catalog(), &mut io::sink()).unwrap();
    let s = state(&root, feed()).unwrap().unwrap();
    assert_eq!((s.addresses, s.filtered.full_space), (0, 1));
    let before = snapshot(&root);
    recover(&mut root, &catalog(), &mut io::sink()).unwrap();
    assert_eq!(before, snapshot(&root));
    for entry in fs::read_dir(root.path().join("data/feeds/testfeed")).unwrap() {
        assert!(
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".iprange-publish-"),
            "abandoned pre-publication output leaked"
        );
    }
}

fn rejection_config() -> Source {
    let mut source = config();
    source.processor = vec![ProcessorStep {
        name: "json_path".into(),
        args: BTreeMap::from([("path".into(), "$.values[*]".into())]),
    }];
    source
}
#[test]
fn rejected_updates_preserve_history_deduplicate_and_allow_changed_input() {
    let f = Fixture::new();
    let mut root = Root::open(&f.0).unwrap();
    run(&mut root, 200000, "1.0.0.1\n");
    let before = snapshot(&root);
    for stamp in [203600, 207200] {
        enqueue(&root, stamp, "not-json");
        let error = apply(&mut root, feed(), &rejection_config(), &mut io::sink()).unwrap_err();
        assert!(is_rejected(&error), "{error}");
        assert_eq!(before, snapshot(&root));
        recover(&mut root, &catalog(), &mut io::sink()).unwrap();
        assert_eq!(before, snapshot(&root));
    }
    let directory = root.path().join("data/feeds/testfeed/quarantine");
    let records: Vec<_> = fs::read_dir(&directory)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(records.len(), 1);
    assert_eq!(fs::read(records[0].join("body")).unwrap(), b"not-json");
    let intent: Intent = files::read_json(&records[0].join("record.json")).unwrap();
    assert_eq!(intent.receipt.stamp, 203600);
    assert_eq!(intent.processors, rejection_config().processor);
    enqueue(&root, 210800, r#"{"values":["1.0.0.2"]}"#);
    let state = apply(&mut root, feed(), &rejection_config(), &mut io::sink()).unwrap();
    assert_eq!((state.addresses, state.added, state.removed), (1, 1, 1));
    enqueue(&root, 214400, "1.0.0.3");
    assert!(is_rejected(
        &apply(&mut root, feed(), &rejection_config(), &mut io::sink()).unwrap_err()
    ));
    assert_eq!(fs::read_dir(&directory).unwrap().count(), 2);
    enqueue(&root, 218000, "1.0.0.3");
    assert_eq!(
        apply(&mut root, feed(), &config(), &mut io::sink())
            .unwrap()
            .addresses,
        1
    );
    assert_eq!(ranges(&root, "testfeed"), vec![(0x01000003, 0x01000003)]);
}
#[test]
fn rejection_crashes_preserve_evidence_and_committed_history() {
    for point in [
        "reject.reason",
        "reject.marker",
        "reject.copy",
        "reject.archive",
        "reject.body",
        "reject.receipt",
        "reject.active",
        "reject.done",
    ] {
        let f = Fixture::new();
        let mut root = Root::open(&f.0).unwrap();
        run(&mut root, 200000, "1.0.0.1\n");
        let before = snapshot(&root);
        enqueue(&root, 203600, "not-json");
        drop(root);
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "store::tests::crash_helper"])
            .env("INGESTER_TEST_ROOT", &f.0)
            .env("INGESTER_TEST_REJECT", "1")
            .env("INGESTER_TEST_CRASH_AT", point)
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(86), "{point}");
        let mut root = Root::open(&f.0).unwrap();
        for _ in 0..2 {
            recover(&mut root, &catalog(), &mut io::sink()).unwrap();
        }
        assert_eq!(before, snapshot(&root), "{point}");
        assert!(!root.path().join("spool/inbox/testfeed").exists());
        let directory = root.path().join("data/feeds/testfeed/quarantine");
        let records: Vec<_> = fs::read_dir(directory)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(records.len(), 1);
        assert_eq!(fs::read(records[0].join("body")).unwrap(), b"not-json");
    }
}
#[test]
fn corruption_and_published_updates_cannot_be_quarantined() {
    let f = Fixture::new();
    let mut root = Root::open(&f.0).unwrap();
    let state = run(&mut root, 200000, "1.0.0.1\n");
    let before = snapshot(&root);
    enqueue(&root, 203600, "not-json");
    fs::write(root.path().join("spool/inbox/testfeed/body"), b"changed").unwrap();
    let error = apply(&mut root, feed(), &rejection_config(), &mut io::sink()).unwrap_err();
    assert!(!is_rejected(&error));
    assert_eq!(before, snapshot(&root));
    assert!(!root.path().join("data/feeds/testfeed/quarantine").exists());
    let paths = Paths::new(&root, feed()).unwrap();
    let intent = Intent {
        derived: false,
        id: Identity {
            feed: feed().as_str().into(),
            stamp: state.receipt.stamp,
            hash: state.receipt.hash.clone(),
            policy_version: 1,
        },
        receipt: state.receipt,
        processors: vec![],
        history: vec![],
        parent: None,
    };
    files::json(&paths.apply.join("rejected.json"), &intent).unwrap();
    assert!(rejection::finish(&paths).is_err());
    assert_eq!(before, snapshot(&root));
}

#[test]
fn rejection_marker_conflict_preserves_accepted_evidence() {
    let f = Fixture::new();
    let root = Root::open(&f.0).unwrap();
    enqueue(&root, 203600, "not-json");
    let paths = Paths::new(&root, feed()).unwrap();
    let receipt: Receipt = files::read_json(&paths.inbox.join("receipt.json")).unwrap();
    let accepted = Intent {
        derived: false,
        id: Identity {
            feed: feed().as_str().into(),
            stamp: receipt.stamp,
            hash: receipt.hash.clone(),
            policy_version: 1,
        },
        receipt,
        processors: rejection_config().processor,
        history: vec![1440],
        parent: None,
    };
    files::json(&paths.apply.join("intent.json"), &accepted).unwrap();
    let mut conflicting = accepted.clone();
    conflicting.history = vec![10080];
    files::json(&paths.apply.join("rejected.json"), &conflicting).unwrap();
    assert!(rejection::finish(&paths).is_err());
    assert_eq!(
        files::read_json::<Intent>(&paths.apply.join("intent.json")).unwrap(),
        accepted
    );
    assert_eq!(fs::read(paths.inbox.join("body")).unwrap(), b"not-json");
    assert!(!paths.dir.join("quarantine").exists());
}

#[test]
fn successful_replay_cleans_pre_marker_rejection_reason() {
    let f = Fixture::new();
    let mut root = Root::open(&f.0).unwrap();
    run(&mut root, 200000, "1.0.0.1\n");
    enqueue(&root, 203600, "1.0.0.2\n");
    let paths = Paths::new(&root, feed()).unwrap();
    files::json(
        &paths.apply.join("reason.json"),
        &"prior extraction failure",
    )
    .unwrap();
    fs::write(paths.apply.join("reason.pending"), b"partial").unwrap();
    let result = apply(&mut root, feed(), &config(), &mut io::sink()).unwrap();
    assert_eq!(result.addresses, 1);
    assert!(!paths.apply.exists());
    recover(&mut root, &catalog(), &mut io::sink()).unwrap();
}

#[test]
#[ignore = "explicit full cached-catalog C final-set parity gate"]
fn cached_catalog_matches_c() {
    use std::process::{Command, Stdio};
    let directory = PathBuf::from(std::env::var_os("INGESTER_PARITY_ROOT").unwrap());
    let root = Root::open(&directory).unwrap();
    let catalog =
        crate::catalog::load(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../configs/firehol"))
            .unwrap();
    let scratch = Fixture::new();
    let mut checked = 0;
    let mut missing = 0;
    let mut c_rejected = 0;
    let mut dns_rejected = 0;
    for (feed, source) in catalog.sources {
        let published = state(&root, feed).unwrap();
        let body = root
            .path()
            .join("data/feeds")
            .join(feed.as_str())
            .join(published.as_ref().map_or("raw", |m| m.raw_file()));
        let current = root.path().join("data/feeds").join(feed.as_str()).join(
            published
                .as_ref()
                .map_or("current.ipv4.v4", |m| m.current_file()),
        );
        if !body.try_exists().unwrap() || !current.try_exists().unwrap() {
            missing += 1;
            continue;
        }
        let pipeline = crate::extract::Pipeline::new(&source.processor).unwrap();
        let input = scratch.0.join("input");
        io::copy(
            &mut pipeline.reader(BufReader::new(File::open(body).unwrap())),
            &mut File::create(&input).unwrap(),
        )
        .unwrap();
        let output = scratch.0.join("output");
        let status = Command::new("/usr/bin/iprange")
            .arg(&input)
            .stdout(Stdio::from(File::create(&output).unwrap()))
            .stderr(Stdio::from(
                File::create(scratch.0.join("diagnostics")).unwrap(),
            ))
            .status()
            .unwrap();
        if !status.success() {
            let diagnostic = std::fs::read_to_string(scratch.0.join("diagnostics")).unwrap();
            if diagnostic.contains("Cannot understand line No") {
                c_rejected += 1;
                println!(
                    "{}: C rejects malformed records; not compared",
                    feed.as_str()
                );
            } else if diagnostic.contains("iprange: DNS:")
                && diagnostic.contains("failed permanently")
                && diagnostic.contains("Cannot load ipset")
            {
                dns_rejected += 1;
                println!(
                    "{}: C aborts after DNS failure; not compared",
                    feed.as_str()
                );
            } else {
                panic!("C reference failed for {}", feed.as_str());
            }
            continue;
        }
        let reader = ImmutableReader::open(&current).unwrap();
        let mut actual = reader.named_feed_source_v4(feed.as_str()).unwrap();
        let mut batch = Vec::new().into_iter();
        let mut count = 0;
        let mut compare = |expected: Option<(u32, u32)>| {
            if matches!(expected, Some((0, 0)) | Some((0, u32::MAX))) {
                return;
            }
            let next = match batch.next() {
                Some(value) => Some(value),
                None => {
                    batch = actual
                        .next_batch()
                        .unwrap()
                        .unwrap_or_default()
                        .iter()
                        .map(|r| (r.from.0, r.to.0))
                        .collect::<Vec<_>>()
                        .into_iter();
                    batch.next()
                }
            };
            assert_eq!(next, expected, "{} interval {count}", feed.as_str());
            count += usize::from(expected.is_some());
        };
        let parser = Parser::new(
            BufReader::new(File::open(output).unwrap()),
            &[],
            feed,
            io::sink(),
        )
        .unwrap();
        let mut pending: Option<(u32, u32)> = None;
        for range in parser {
            let range = range.unwrap();
            if let Some(last) = pending.as_mut() {
                if u64::from(last.1) + 1 >= u64::from(range.from) {
                    last.1 = last.1.max(range.to);
                    continue;
                }
                compare(pending.take());
            }
            pending = Some((range.from, range.to));
        }
        if pending.is_some() {
            compare(pending);
        }
        compare(None);
        checked += 1;
        println!(
            "{}: {count} normalized intervals match C with20A",
            feed.as_str()
        );
    }
    assert!(checked > 0);
    println!(
        "C final-set comparison: checked={checked}, missing={missing}, c_rejected={c_rejected}, dns_rejected={dns_rejected}"
    );
}

#[test]
fn bare_inbox_replay_preserves_accepted_policy() {
    let f = Fixture::new();
    let mut root = Root::open(&f.0).unwrap();
    let mut original = config();
    original.history.clear();
    crate::fetch::Fetcher::for_source(&original)
        .unwrap()
        .accept(&mut root, feed(), &b"192.0.2.1\n"[..], None)
        .unwrap();
    recover(&mut root, &catalog(), &mut io::sink()).unwrap();
    assert!(state(&root, feed()).unwrap().unwrap().history.is_empty());
}

fn legacy_range(p: PathBuf, l: u32, h: u32) {
    let mut bytes=format!("iprange binary format v1.0\noptimized\nrecord size 8\nrecords 1\nbytes 12\nlines 1\nunique ips {}\n",h-l+1).into_bytes();
    for x in [0x1a2b3c4d, l, h] {
        bytes.extend(x.to_be_bytes())
    }
    fs::write(p, bytes).unwrap()
}

#[test]
fn epoch_observation_requires_exact_cohort_coverage() {
    let tmp = Fixture::new();
    let base = tmp.0.join("legacy");
    let lib = base.join("lib/testfeed");
    fs::create_dir_all(lib.join("new")).unwrap();
    legacy_range(lib.join("latest"), 1, 5);
    File::open(lib.join("latest"))
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH)
        .unwrap();
    legacy_range(lib.join("new/100"), 1, 2);
    legacy_range(lib.join("new/200"), 4, 6);
    fs::write(
        lib.join("retention_cohorts.csv"),
        "date_added,ips\n100,2\n200,3\n",
    )
    .unwrap();
    let wrong = tmp.0.join("wrong");
    assert!(import_history(&catalog(), &base, &wrong).is_err());
    assert!(Root::open(&wrong).is_err());
    legacy_range(lib.join("new/200"), 3, 5);
    let out = tmp.0.join("ok");
    import_history(&catalog(), &base, &out).unwrap();
    let report: serde_json::Value = files::read_json(&out.join("import.json")).unwrap();
    assert_eq!(report["testfeed"]["observation_from_cohorts"], 200);
    assert_eq!(
        report["testfeed"]["resolved"],
        serde_json::json!({"100":2,"200":3})
    );
    let root = Root::open(&out).unwrap();
    assert_eq!(state(&root, feed()).unwrap().unwrap().receipt.stamp, 200);
    assert_central(&root);
}
#[test]
fn legacy_import_continues_history() {
    let tmp = Fixture::new();
    let base = tmp.0.join("legacy");
    let out = tmp.0.join("new");
    let lib = base.join("lib/testfeed");
    let hist = base.join("data/history/testfeed");
    fs::create_dir_all(lib.join("new")).unwrap();
    fs::create_dir_all(&hist).unwrap();
    legacy_range(lib.join("latest"), 1, 5);
    File::open(lib.join("latest"))
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(200000))
        .unwrap();
    legacy_range(lib.join("new/100"), 1, 2);
    legacy_range(lib.join("new/200.set"), 2, 3);
    legacy_range(hist.join("1970-01-03.set"), 1, 8);
    legacy_range(hist.join("180000.set"), 1, 3);
    legacy_range(hist.join("190000.set"), 1, 4);
    fs::write(base.join("data/testfeed.source"), b"raw").unwrap();
    fs::write(lib.join("retention_cohorts.csv"), "date_added,ips\n100,3\n").unwrap();
    let rows = format!(
        "DateTime,Entries,UniqueIPs\n{}\x00\x00200000,1,5",
        "100,1,2\n".repeat(20000)
    );
    fs::write(lib.join("history.csv"), &rows).unwrap();
    let before = ledger::digest(&lib.join("history.csv")).unwrap();
    let cache = base.join("data/.cache.json");
    fs::write(
        &cache,
        br#"{"entries":{"testfeed":{
            "download_failures":66, "failure_started_date":150000,
            "checked_date":190000, "last_status":"updated"
        }}}"#,
    )
    .unwrap();
    let cache_before = ledger::digest(&cache).unwrap();
    assert!(import_history(&catalog(), &base, &base.join("nested")).is_err());
    assert_eq!(import_history(&catalog(), &base, &out).unwrap(), 3);
    assert!(import_history(&catalog(), &base, &out).is_err());
    let report: serde_json::Value = files::read_json(&out.join("import.json")).unwrap();
    let a = &report["testfeed"];
    assert_eq!(
        a["resolved"],
        serde_json::json!({"100":2,"200":1,"190000":1,"200000":1})
    );
    assert_eq!(a["padded_timestamps"], 1);
    assert_eq!(a["overlapping"], 1);
    assert_eq!(a["estimated"], 2);
    assert_eq!(a["latest_only"], 1);
    assert_eq!(a["index_matches"], false);
    assert_eq!(
        fs::read(out.join("data/feeds/testfeed/raw")).unwrap(),
        b"raw"
    );
    let mut root = Root::open(&out).unwrap();
    for _ in 0..2 {
        recover(&mut root, &catalog(), &mut io::sink()).unwrap();
    }
    assert_central(&root);
    assert_eq!(ledger::digest(&cache).unwrap(), cache_before);
    let now = 200000 + 61 * 86400;
    let c = merge_fixture_catalog();
    let failures = crate::daemon::replay_failures(&root, &c, now).unwrap();
    assert_eq!(failures["testfeed"], 150000);
    let initial = refresh_merges(&mut root, &c, now, &failures).unwrap();
    assert_eq!(initial.merges["derived"].included, ["testfeed"]);
    assert_eq!(ranges(&root, "derived"), vec![(1, 5)]);
    assert_eq!(ranges(&root, "testfeed_1d"), vec![(1, 8)]);
    assert!(!out.join("data/feeds/testfeed_1d/history.csv").exists());
    let dir = out.join("data/feeds/testfeed");
    assert_eq!(
        fs::read_to_string(dir.join("history.csv")).unwrap(),
        format!("{rows}\n")
    );
    let next = run(&mut root, 200001, "0.0.0.1\n");
    assert!(crate::daemon::replay_failures(&root, &catalog(), 200001)
        .unwrap()
        .is_empty());
    assert_eq!(next.removed, 4);
    assert_central(&root);
    assert_eq!(
        fs::read_to_string(dir.join("history.csv")).unwrap(),
        format!("{rows}\n200001,1,1\n")
    );
    assert!(fs::read_to_string(dir.join("retention.csv"))
        .unwrap()
        .contains("200001,190000,3,1"));
    assert_eq!(ledger::digest(&lib.join("history.csv")).unwrap(), before);
    fs::write(lib.join("latest"), "broken").unwrap();
    let partial = tmp.0.join("partial");
    assert!(import_history(&catalog(), &base, &partial).is_err());
    assert!(Root::open(&partial).is_err());
}

#[test]
fn merge_saved_exclusion_warning() {
    use crate::merge::{Composition, Health, Input, Status};
    let f = Fixture::new();
    let mut root = Root::open(&f.0).unwrap();
    run(&mut root, 200000, "1.0.0.1\n1.0.0.2\n");
    run(&mut root, 203600, "1.0.0.2\n");
    let config = crate::catalog::Merge {
        category: String::new(),
        roles: vec![],
        exclude_from_unmaintained: false,
        frequency: None,
        history: vec![],
        ipv: Some("ipv4".into()),
        sources: vec!["testfeed_1d".into()],
        exclude: vec!["testfeed".into()],
    };
    let name = FeedName::new("merged").unwrap();
    let evaluate = |enabled, usable, health| {
        Composition::evaluate(name, &config, |n| {
            Ok(if n == feed() {
                Input {
                    enabled,
                    usable,
                    health,
                }
            } else {
                Input {
                    enabled: true,
                    usable: true,
                    health: Health::Healthy,
                }
            })
        })
        .unwrap()
    };
    for health in [
        Health::Archived,
        Health::Unmaintained,
        Health::Failing,
        Health::Healthy,
    ] {
        let result = evaluate(true, true, health);
        assert_eq!(result.status, Status::Ready);
        assert_eq!(result.subtracted, ["testfeed"]);
        assert_eq!(
            result.warnings.len(),
            usize::from(health != Health::Healthy)
        );
        if let Some(w) = result.warnings.first() {
            assert_eq!(w.input, "testfeed");
            assert_eq!(w.health, health)
        }
        let path = result.materialize(&mut root, b"{}").unwrap();
        let reader = ImmutableReader::open(path).unwrap();
        let mut source = reader.named_feed_source_v4("merged").unwrap();
        let batch = source.next_batch().unwrap().unwrap();
        assert_eq!(batch.len(), 1);
        assert_eq!((batch[0].from.0, batch[0].to.0), (0x01000001, 0x01000001));
        assert!(source.next_batch().unwrap().is_none());
    }
    for result in [
        evaluate(false, true, Health::Archived),
        evaluate(true, false, Health::Healthy),
    ] {
        assert_eq!(result.status, Status::Blocked);
        assert!(result.materialize(&mut root, b"{}").is_err());
    }
    let disabled = Composition::evaluate(name, &config, |n| {
        assert_ne!(n, feed());
        Ok(Input {
            enabled: true,
            usable: true,
            health: Health::Archived,
        })
    })
    .unwrap();
    assert_eq!(disabled.status, Status::Disabled);
}

#[test]
fn merge_dependency_recovery_and_health() {
    let f = Fixture::new();
    let mut root = Root::open(&f.0).unwrap();
    let mut c = catalog();
    let name = |s: &str| FeedName::new(s).unwrap();
    let add = |c: &mut crate::catalog::Catalog, n: &str, yaml: &str| {
        c.merges
            .insert(name(n), serde_saphyr::from_str(yaml).unwrap());
    };
    add(
        &mut c,
        "inner",
        "sources: [testfeed_1d]\nexclude: [testfeed]\nhistory: [1440]",
    );
    add(&mut c, "combined", "sources: [inner, inner_1d]");
    run(&mut root, 200000, "1.0.0.1\n1.0.0.2\n");
    run(&mut root, 203600, "1.0.0.2\n");
    let failures = BTreeMap::from([("testfeed".to_owned(), 203600)]);
    let report = refresh_merges(&mut root, &c, 203600, &failures).unwrap();
    assert_eq!(report.merges["inner"].warnings.len(), 1);
    for n in ["inner", "inner_1d", "combined"] {
        assert_eq!(ranges(&root, n), vec![(0x01000001, 0x01000001)])
    }
    let path = f.0.join("data/feeds/combined/history.csv");
    let before = fs::read(&path).unwrap();
    recover(&mut root, &c, &mut io::sink()).unwrap();
    let report = refresh_merges(&mut root, &c, 203601, &BTreeMap::new()).unwrap();
    assert!(report.merges["inner"].warnings.is_empty());
    assert_eq!(fs::read(&path).unwrap(), before);
    run(&mut root, 207200, "1.0.0.1\n1.0.0.2\n");
    refresh_merges(&mut root, &c, 207200, &BTreeMap::new()).unwrap();
    assert!(ranges(&root, "inner").is_empty());
    assert_eq!(ranges(&root, "combined"), vec![(0x01000001, 0x01000001)]);
    add(&mut c, "inner", "sources: [combined]");
    assert!(validate_namespace(&c).is_err());
}
#[test]
fn merge_real_dependency_graph() {
    let c = crate::catalog::load(Path::new("../configs/firehol")).unwrap();
    validate_namespace(&c).unwrap();
    let f = Fixture::new();
    let mut root = Root::open(&f.0).unwrap();
    let report = refresh_merges(&mut root, &c, 1000, &BTreeMap::new()).unwrap();
    assert_eq!(report.merges.len(), 13);
    assert!(report
        .merges
        .values()
        .all(|m| m.status == crate::merge::Status::Blocked));
}

fn merge_fixture_catalog() -> crate::catalog::Catalog {
    let mut c = catalog();
    c.merges.insert(
        FeedName::new("derived").unwrap(),
        serde_saphyr::from_str("sources: [testfeed]\nhistory: [1440]").unwrap(),
    );
    c
}
#[test]
#[ignore = "merge crash helper"]
fn merge_crash_helper() {
    let p = std::env::var_os("INGESTER_TEST_ROOT").unwrap();
    let mut root = Root::open(Path::new(&p)).unwrap();
    refresh_merges(
        &mut root,
        &merge_fixture_catalog(),
        200000,
        &BTreeMap::new(),
    )
    .unwrap();
}
#[test]
fn merge_crash_recovers_once() {
    let f = Fixture::new();
    let mut root = Root::open(&f.0).unwrap();
    run(&mut root, 200000, "1.0.0.1\n");
    drop(root);
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "store::tests::merge_crash_helper"])
        .env("INGESTER_TEST_ROOT", &f.0)
        .env("INGESTER_TEST_CRASH_AT", "merge.intent")
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(86));
    let mut root = Root::open(&f.0).unwrap();
    let c = merge_fixture_catalog();
    for _ in 0..2 {
        recover(&mut root, &c, &mut io::sink()).unwrap();
        refresh_merges(&mut root, &c, 200001, &BTreeMap::new()).unwrap();
    }
    for n in ["derived", "derived_1d"] {
        assert_eq!(ranges(&root, n), vec![(0x01000001, 0x01000001)]);
        assert_eq!(
            fs::read_to_string(f.0.join("data/feeds").join(n).join("history.csv"))
                .unwrap()
                .lines()
                .count(),
            2
        );
    }
}

#[test]
#[ignore = "subprocess crash helper"]
fn central_batch_child() {
    let path = std::env::var_os("INGESTER_TEST_ROOT").unwrap();
    let root = Root::open(Path::new(&path)).unwrap();
    let mut batch = Batch::default();
    let mut source = config();
    source.history.clear();
    for name in ["testfeed", "peer"] {
        batch
            .stage(&root, FeedName::new(name).unwrap(), &source)
            .unwrap();
    }
    checkpoint("batch.staged");
    batch.publish(&root).unwrap();
}

#[test]
fn central_batch_replays_both_sides_of_publication_once() {
    for point in [
        "batch.staged",
        "batch.prepared",
        "batch.published",
        "feed_state",
    ] {
        let f = Fixture::new();
        let root = Root::open(&f.0).unwrap();
        enqueue(&root, 200000, "1.0.0.1\n1.0.0.2\n");
        let inbox = root.path().join("spool/inbox");
        fs::rename(inbox.join("testfeed"), inbox.join("peer")).unwrap();
        enqueue(&root, 200000, "1.0.0.2\n1.0.0.3\n");
        drop(root);
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "store::tests::central_batch_child"])
            .env("INGESTER_TEST_ROOT", &f.0)
            .env("INGESTER_TEST_CRASH_AT", point)
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(86), "{point}");
        let mut root = Root::open(&f.0).unwrap();
        let mut c = catalog();
        c.sources.insert(FeedName::new("peer").unwrap(), config());
        for source in c.sources.values_mut() {
            source.history.clear();
        }
        for _ in 0..2 {
            recover(&mut root, &c, &mut io::sink()).unwrap();
            let mut reader = sdk::reader(&root.path().join("data/central/ipv4.v4")).unwrap();
            assert_eq!(
                reader.info().unwrap().transaction_id,
                if point == "batch.staged" { 3 } else { 2 },
                "{point}"
            );
            for name in ["testfeed", "peer"] {
                let mut source = reader.named_feed_source_v4(name).unwrap();
                let mut actual = Vec::new();
                while let Some(b) = source.next_batch().unwrap() {
                    actual.extend(b.iter().map(|r| (r.from.0, r.to.0)));
                }
                assert_eq!(actual, ranges(&root, name));
                assert!(!inbox.join(name).exists());
            }
            sdk::close_reader(&mut reader).unwrap();
        }
    }
}

#[test]
fn parallel_import_preserves_ledger_only_feeds_and_fails_as_one_unit() {
    let tmp = Fixture::new();
    let base = tmp.0.join("legacy");
    let mut catalog = crate::catalog::Catalog::default();
    let history = b"DateTime,Entries,UniqueIPs\n100,1,1\n90,1,1\n";
    for i in 0..6 {
        let name = format!("family{i}");
        let mut source = config();
        source.history.clear();
        catalog
            .sources
            .insert(FeedName::new(&name).unwrap(), source);
        let lib = base.join("lib").join(name);
        fs::create_dir_all(&lib).unwrap();
        fs::write(lib.join("history.csv"), history).unwrap();
        if i != 3 {
            legacy_range(lib.join("latest"), i, i);
        }
    }
    let out = tmp.0.join("new");
    assert_eq!(import_history(&catalog, &base, &out).unwrap(), 5);
    let audit: serde_json::Value = files::read_json(&out.join("import.json")).unwrap();
    let root = Root::open(&out).unwrap();
    for i in 0..6 {
        let name = format!("family{i}");
        let dir = out.join("data/feeds").join(&name);
        assert_eq!(fs::read(dir.join("history.csv")).unwrap(), history);
        assert_eq!(audit[&name]["ledgers"]["history.csv"][1], 1);
        assert!(!dir.join("apply").exists());
        assert_eq!(dir.join("metadata.json").exists(), i != 3);
        if i != 3 {
            assert_eq!(ranges(&root, &name), [(i, i)]);
        }
    }
    fs::write(base.join("lib/family4/latest"), b"broken").unwrap();
    let failed = tmp.0.join("failed");
    assert!(import_history(&catalog, &base, &failed).is_err());
    assert!(failed.join("import.incomplete").exists());
    assert!(!failed.join("data/central/ipv4.v4").exists());
    assert!(Root::open(&failed).is_err());
}

#[test]
fn import_streams_raw_and_preserves_ledger_line_rules() {
    let tmp = Fixture::new();
    let base = tmp.0.join("legacy");
    let lib = base.join("lib/dshield");
    fs::create_dir_all(&lib).unwrap();
    fs::create_dir(base.join("data")).unwrap();
    let raw = vec![0x81; 150_000];
    fs::write(base.join("data/dshield.source"), &raw).unwrap();
    let changes = b"DateTime,AddedIPs,RemovedIPs\r\n\r\n100,1,2\r\n90,3,4\r";
    fs::write(lib.join("changesets.csv"), changes).unwrap();
    let history = format!(
        "DateTime,Entries,UniqueIPs\n11527305403,19,5120\n\0\x001527305404,{},1",
        "2".repeat(600000)
    );
    fs::write(lib.join("history.csv"), &history).unwrap();
    fs::write(lib.join("retention.csv"), []).unwrap();
    let mut catalog = crate::catalog::Catalog::default();
    let mut source = config();
    source.history.clear();
    catalog
        .sources
        .insert(FeedName::new("dshield").unwrap(), source);
    let out = tmp.0.join("new");
    assert_eq!(import_history(&catalog, &base, &out).unwrap(), 0);
    let dir = out.join("data/feeds/dshield");
    assert!(fs::read(out.join("data/feeds/dshield/raw")).unwrap() == raw);
    assert!(!dir.join("retention.csv").exists());
    assert_eq!(
        fs::read(dir.join("changesets.csv")).unwrap(),
        b"DateTime,IPsAdded,IPsRemoved\n\n100,1,2\n90,3,4\r\n"
    );
    assert!(
        fs::read_to_string(dir.join("history.csv")).unwrap()
            == history.replace("11527305403", "1527305403") + "\n"
    );
    let audit: serde_json::Value = files::read_json(&out.join("import.json")).unwrap();
    let a = &audit["dshield"];
    assert_eq!(a["corrected"], 1);
    assert_eq!(a["padded_timestamps"], 1);
    assert_eq!(a["ledgers"]["changesets.csv"][1], 1);
    for name in ["history.csv", "changesets.csv", "retention.csv"] {
        assert_eq!(
            a["source"][format!("lib/dshield/{name}")],
            ledger::digest(&lib.join(name)).unwrap().1
        );
    }
    fs::write(lib.join("changesets.csv"), b"header\n1,2,3\n2,3,\xff").unwrap();
    let failed = tmp.0.join("failed");
    assert!(import_history(&catalog, &base, &failed).is_err());
    assert!(Root::open(&failed).is_err());
}

#[test]
#[ignore]
fn import_crash_helper() {
    let dir = PathBuf::from(std::env::var_os("INGESTER_TEST_ROOT").unwrap());
    let result = import_history(&catalog(), &dir.join("legacy"), &dir.join("new"));
    if std::env::var_os("INGESTER_TEST_PRIVATE_MODE").is_some() {
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("IPRANGE_CREATOR_ONLY"));
    } else {
        result.unwrap();
    }
}

#[test]
fn completed_files_remain_inaccessible_until_import_handoff() {
    let tmp = Fixture::new();
    let lib = tmp.0.join("legacy/lib/testfeed");
    fs::create_dir_all(&lib).unwrap();
    legacy_range(lib.join("latest"), 1, 5);
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "store::tests::import_crash_helper"])
        .env("INGESTER_TEST_ROOT", &tmp.0)
        .env("INGESTER_TEST_PRIVATE_MODE", "1")
        .env("IPRANGE_CREATOR_ONLY", "1")
        .status()
        .unwrap();
    assert!(status.success());
    assert!(!tmp.0.join("new").exists());
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "store::tests::import_crash_helper"])
        .env("INGESTER_TEST_ROOT", &tmp.0)
        .env("INGESTER_TEST_CRASH_AT", "import.before_complete")
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(86));
    let out = tmp.0.join("new");
    assert!(out.join("import.json").is_file());
    assert!(out.join("data/central/ipv4.v4.readers").is_file());
    assert!(out.join("import.incomplete").is_file());
    assert!(!out.join("import.complete").exists());
    assert!(Root::open(&out).is_err());
}

#[test]
fn html_preserves_previous_xml_feed_but_empty_xml_replaces_it() {
    let f = Fixture::new();
    let mut root = Root::open(&f.0).unwrap();
    run(&mut root, 200000, "1.0.0.1\n");
    let before = snapshot(&root);
    let mut source = config();
    source.processor = vec![ProcessorStep {
        name: "xml_tag".into(),
        args: BTreeMap::new(),
    }];
    enqueue(&root, 203600, "<!DOCTYPE html><html>unavailable</html>");
    let error = apply(&mut root, feed(), &source, &mut io::sink()).unwrap_err();
    assert!(is_rejected(&error));
    assert_eq!(snapshot(&root), before);
    enqueue(&root, 207200, "<feed/>");
    let state = apply(&mut root, feed(), &source, &mut io::sink()).unwrap();
    assert_eq!((state.addresses, state.removed), (0, 1));
}

#[test]
fn passive_reader_keeps_a_revision_across_slot_reuse() {
    use std::io::Read;
    let f = Fixture::new();
    let mut root = Root::open(&f.0).unwrap();
    assert!(FeedSnapshot::open(&f.0, feed()).unwrap().is_none());
    run(&mut root, 200000, "1.0.0.1\n");
    let mut old = FeedSnapshot::open(&f.0, feed()).unwrap().unwrap();
    let mut original = Vec::new();
    File::open(f.0.join("data/feeds/testfeed/current.ipv4.v4"))
        .unwrap()
        .read_to_end(&mut original)
        .unwrap();
    run(&mut root, 200001, "1.0.0.2\n");
    run(&mut root, 200002, "1.0.0.3\n");
    let mut bytes = Vec::new();
    old.current.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, original);
    let mut raw = String::new();
    old.raw.unwrap().read_to_string(&mut raw).unwrap();
    assert_eq!(raw, "1.0.0.1\n");
    let mut history = String::new();
    old.ledgers
        .get_mut("history.csv")
        .unwrap()
        .read_to_string(&mut history)
        .unwrap();
    assert_eq!(history.lines().count(), 2);
    fs::write(f.0.join("import.incomplete"), []).unwrap();
    assert!(FeedSnapshot::open(&f.0, feed()).is_err());
}

#[test]
fn damaged_ledger_cannot_become_the_next_published_baseline() {
    let f = Fixture::new();
    let mut root = Root::open(&f.0).unwrap();
    run(&mut root, 200000, "1.0.0.1\n");
    let dir = f.0.join("data/feeds/testfeed");
    let prior = fs::read(dir.join("metadata.json")).unwrap();
    fs::write(dir.join("history.csv"), b"x").unwrap();
    assert!(FeedSnapshot::open(&f.0, feed()).is_err());
    enqueue(&root, 200001, "1.0.0.2\n");
    let error = apply(&mut root, feed(), &config(), &mut io::sink()).unwrap_err();
    assert!(error.to_string().contains("ledger length"), "{error}");
    assert_eq!(prior, fs::read(dir.join("metadata.json")).unwrap());
}
