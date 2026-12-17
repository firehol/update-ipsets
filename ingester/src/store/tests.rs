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
            let saved_state = fs::read(paths.dir.join("feed.json")).unwrap();
            let saved_history = fs::read(paths.dir.join("history.csv")).unwrap();
            recover(&mut root, &catalog(), &mut io::sink()).unwrap();
            assert_eq!(fs::read(paths.dir.join("feed.json")).unwrap(), saved_state);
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
    let mut catalog = catalog();
    if std::env::var_os("INGESTER_TEST_REJECT").is_some() {
        catalog.sources.insert(feed(), rejection_config());
    }
    recover(&mut root, &catalog, &mut io::sink()).unwrap();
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
    use std::io::BufReader;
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
    for entry in fs::read_dir(root.path().join("state/feeds/testfeed")).unwrap() {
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
    let directory = root.path().join("state/feeds/testfeed/quarantine");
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
        let directory = root.path().join("state/feeds/testfeed/quarantine");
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
    assert!(!root.path().join("state/feeds/testfeed/quarantine").exists());
    let paths = Paths::new(&root, feed()).unwrap();
    let intent = Intent {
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
        let body = root
            .path()
            .join("spool/cache")
            .join(feed.as_str())
            .join("body");
        let current = root
            .path()
            .join("state/feeds")
            .join(feed.as_str())
            .join("current.ipv4.v4");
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
