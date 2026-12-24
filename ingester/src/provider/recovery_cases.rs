use super::*;
use crate::store::files;

const ROW: &str = "1.0.0.0\t1.0.0.9\t64512\tZZ\tOriginal\n";

#[test]
fn acquisition_replay_requires_component_ownership_and_valid_receipt() {
    let f = Fixture::new();
    let (mut root, name, _, paths) = staged(&f, ROW);
    let held = Root::open(&f.0.join("spool/provider-inputs/test/component0")).unwrap();
    assert!(recover(&mut root).is_err());
    assert!(current(&root, name).unwrap().is_none());
    drop(held);
    let receipt = paths[0].with_file_name("receipt.json");
    fs::write(&receipt, b"{}").unwrap();
    assert!(recover(&mut root).is_err());
    assert!(paths[0].exists());
    assert!(current(&root, name).unwrap().is_none());
}

#[test]
fn only_renamed_inbox_is_replayed_after_acquisition_interruption() {
    for renamed in [false, true] {
        let f = Fixture::new();
        let (mut root, name, _, paths) = staged(&f, ROW);
        let spool = f.0.join("spool/provider-inputs/test/component0/spool");
        fs::create_dir(spool.join("fetch")).unwrap();
        if !renamed {
            fs::rename(spool.join("inbox/body"), spool.join("fetch/body")).unwrap();
        }
        recover(&mut root).unwrap();
        recover(&mut root).unwrap();
        assert_eq!(open(&root, name).unwrap().is_some(), renamed);
        assert!(!paths[0].exists());
        assert!(!spool.join("fetch/body").exists());
    }
}

#[test]
fn stale_settlement_and_unknown_residue_cannot_discard_inbox() {
    for residue in [
        "settled.json",
        "component0/spool/inbox/body/extra",
        "component1/spool/fetch/body/body",
    ] {
        let f = Fixture::new();
        let (mut root, name, _, paths) = staged(&f, ROW);
        let file = f.0.join("spool/provider-inputs/test").join(residue);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, b"true").unwrap();
        assert!(recover(&mut root).is_err(), "{residue}");
        assert!(current(&root, name).unwrap().is_none());
        assert_eq!(fs::read(file).unwrap(), b"true");
        assert!(paths[0].exists());
    }
}

#[test]
fn quarantine_and_cleanup_resume_without_replacing_current() {
    for point in ["rejected", "archived_body", "quarantine", "cleanup"] {
        let f = Fixture::new();
        let (mut root, name, inputs, paths) = staged(&f, ROW);
        let old = publish::publish(&mut root, name, "asn", inputs, &paths, 100).unwrap();
        recovery::finish(&root, name).unwrap();
        let bad = f.gzip("bad.gz", "1.0.0.9\t1.0.0.0\t64513\tZZ\tBroken\n");
        stage_body(&root, name, bad.clone());
        drop(root);
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "provider::tests::publication_child"])
            .env("PROVIDER_TEST_ROOT", &f.0)
            .env("INGESTER_PROVIDER_CRASH", point)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(86), "{point}");
        let mut root = Root::open(&f.0).unwrap();
        recover(&mut root).unwrap();
        recover(&mut root).unwrap();
        assert_eq!(open(&root, name).unwrap().unwrap().manifest, old);
        let dir = f.0.join("data/providers/test");
        let archive = fs::read_dir(dir.join("quarantine"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert_eq!(
            fs::read(archive.join("component0")).unwrap(),
            fs::read(bad).unwrap()
        );
        assert!(archive.join("intent.json").exists());
        assert!(archive.join("reason.json").exists());
        let status: serde_json::Value = files::read_json(&dir.join("attempt.json")).unwrap();
        assert_eq!(status["status"], "rejected");
        assert_eq!(status["selected"]["stamp"], 100);
        assert_eq!(fs::read_dir(dir.join("apply")).unwrap().count(), 0);
    }
}

#[test]
fn acquisition_settings_change_rebuilds_identical_body() {
    let f = Fixture::new();
    let (mut root, name, inputs, paths) = staged(&f, ROW);
    let old = publish::publish(&mut root, name, "asn", inputs, &paths, 100).unwrap();
    recovery::finish(&root, name).unwrap();
    let mut s = source("iptoasn_combined_tsv", "asn", Family::Both);
    let body = f.0.join("staged.gz");
    assert!(matches!(
        import_files(&mut root, name, &s, std::slice::from_ref(&body)).unwrap(),
        Outcome::Unchanged(_)
    ));
    s.attributes
        .insert("no_if_modified_since".into(), "true".into());
    let Outcome::Applied(new) = import_files(&mut root, name, &s, &[body]).unwrap() else {
        panic!("expected rebuilt provider")
    };
    assert_eq!(old.inputs, new.inputs);
    assert_ne!(old.settings_hash, new.settings_hash);
    assert_ne!(old.generation, new.generation);
}

#[test]
fn workspace_without_intent_is_never_claimed_by_a_new_attempt() {
    for item in ["ranges.bin", "sort-.bin", "sort-1.bin"] {
        let f = Fixture::new();
        let (mut root, name, _, paths) = staged(&f, ROW);
        let work = f.0.join("spool/provider-work/test");
        fs::create_dir_all(&work).unwrap();
        fs::write(work.join(item), b"preserve").unwrap();
        assert!(recover(&mut root).is_err());
        assert!(current(&root, name).unwrap().is_none());
        assert_eq!(fs::read(work.join(item)).unwrap(), b"preserve");
        assert!(paths[0].exists());
    }
}

#[test]
fn retained_limit_counts_every_generation_before_a_dual_build() {
    let f = Fixture::new();
    let (mut root, name, inputs, paths) = staged(&f, ROW);
    let old = publish::publish(&mut root, name, "asn", inputs.clone(), &paths, 100).unwrap();
    recovery::finish(&root, name).unwrap();
    let generations = f.0.join("data/providers/test/generations");
    // Sparse fixtures reserve logical bytes without allocating gigabytes of storage.
    for i in 1..=13 {
        let dir = generations.join(format!("{i:064x}"));
        fs::create_dir(&dir).unwrap();
        File::create(dir.join("ipv4.v4"))
            .unwrap()
            .set_len(1 << 30)
            .unwrap();
    }
    let body = f.gzip("changed.gz", "2.0.0.0\t2.0.0.9\t64513\tZZ\tNew\n");
    stage_body(&root, name, body);
    let e = publish::publish(&mut root, name, "asn", inputs, &paths, 101).unwrap_err();
    assert_eq!(
        crate::extract::input_failure(&e),
        Some("provider retained-generation limit")
    );
    recover(&mut root).unwrap();
    assert_eq!(open(&root, name).unwrap().unwrap().manifest, old);
    assert_eq!(fs::read_dir(generations).unwrap().count(), 15);
}

#[test]
fn settlement_cannot_claim_different_accepted_bytes() {
    let f = Fixture::new();
    let (mut root, name, inputs, paths) = staged(&f, ROW);
    let old = publish::publish(&mut root, name, "asn", inputs, &paths, 100).unwrap();
    recovery::finish(&root, name).unwrap();
    let body = f.gzip("changed.gz", "2.0.0.0\t2.0.0.9\t64513\tZZ\tNew\n");
    stage_body(&root, name, body.clone());
    files::json(&f.0.join("spool/provider-inputs/test/settled.json"), &old).unwrap();
    assert!(recover(&mut root).is_err());
    assert_eq!(fs::read(&paths[0]).unwrap(), fs::read(body).unwrap());
    assert_eq!(current(&root, name).unwrap(), Some(old));
}

#[test]
fn invalid_legacy_url_cannot_poison_acquisition_replay() {
    let f = Fixture::new();
    let mut root = Root::open(&f.0).unwrap();
    let name = FeedName::new("test").unwrap();
    let mut s = Source {
        roles: vec!["asn".into()],
        format: Some("iptoasn_combined_tsv".into()),
        url: Some("file:///invalid".into()),
        ..Source::default()
    };
    let body = f.gzip("input.gz", ROW);
    let error = import_files(&mut root, name, &s, std::slice::from_ref(&body)).unwrap_err();
    assert!(!error.requires_recovery());
    assert!(!f
        .0
        .join("spool/provider-inputs/test/acquisition.json")
        .exists());
    recover(&mut root).unwrap();
    s.url = Some("https://example.invalid/input".into());
    assert!(matches!(
        import_files(&mut root, name, &s, &[body]).unwrap(),
        Outcome::Applied(_)
    ));
}

#[test]
fn settled_replay_keeps_inbox_if_a_selected_family_disappears() {
    let f = Fixture::new();
    let (mut root, name, inputs, paths) = staged(&f, ROW);
    let m = publish::publish(&mut root, name, "asn", inputs, &paths, 100).unwrap();
    recovery::finish(&root, name).unwrap();
    let family =
        f.0.join("data/providers/test/generations")
            .join(m.generation)
            .join("ipv6.v4");
    let saved = f.0.join("saved.v4");
    fs::rename(&family, &saved).unwrap();
    assert!(recover(&mut root).is_err());
    assert!(paths[0].exists());
    assert!(paths[0].with_file_name("receipt.json").exists());
    fs::rename(saved, family).unwrap();
    recover(&mut root).unwrap();
    assert!(!paths[0].exists());
}

#[test]
fn legacy_selection_and_held_reader_survive_bundle_replacement() {
    use sha2::{Digest, Sha256};
    let f = Fixture::new();
    let (mut root, name, inputs, paths) = staged(&f, ROW);
    let components = vec![publish::Component {
        input: inputs[0].clone(),
        hash: publish::hash_file(&paths[0]).unwrap(),
    }];
    let settings_hash = acquisition::settings_hash(&root, name, "asn", &inputs).unwrap();
    let generation = crate::hash::hex(&Sha256::digest(
        serde_json::to_vec(&(1u32, "asn", &settings_hash, &components, 99u32)).unwrap(),
    ));
    let legacy = Manifest {
        schema: 1,
        provider: name.as_str().into(),
        generation,
        settings_hash,
        stamp: 99,
        kind: "asn".into(),
        inputs: components,
        ipv4: true,
        ipv6: true,
    };
    let dir = f.0.join("data/providers/test");
    fs::create_dir_all(dir.join("apply")).unwrap();
    let intent = publish::Intent {
        manifest: legacy.clone(),
        previous: None,
    };
    files::json(&dir.join("apply/intent.json"), &intent).unwrap();
    publish::apply_intent(&mut root, name, &intent, &paths).unwrap();
    recovery::finish(&root, name).unwrap();
    stage_body(&root, name, f.0.join("staged.gz"));
    let first = publish::publish(&mut root, name, "asn", inputs.clone(), &paths, 100).unwrap();
    recovery::finish(&root, name).unwrap();
    let held = open(&root, name).unwrap().unwrap();
    stage_body(
        &root,
        name,
        f.gzip("new.gz", "2.0.0.0\t2.0.0.9\t64513\tZZ\tNew\n"),
    );
    let new = publish::publish(&mut root, name, "asn", inputs, &paths, 101).unwrap();
    recovery::finish(&root, name).unwrap();
    let generations = dir.join("generations");
    assert!(generations
        .join(legacy.generation)
        .join("ipv4.v4")
        .is_file());
    assert!(!generations.join(first.generation).exists());
    assert!(held
        .ipv4
        .unwrap()
        .lookup_direct_v4(Ipv4Key(0x01000001))
        .unwrap()
        .is_some());
    assert_eq!(bundle::stats(&root, name, &new).unwrap()["started_at"], 100);
    assert_eq!(fs::read_dir(generations).unwrap().count(), 2);
}

#[test]
fn conditional_provider_refresh_requires_every_component_and_matching_identity() {
    use std::{
        io::{BufRead, BufReader},
        net::TcpListener,
        time::Duration,
    };
    const DATE: &str = "Mon, 01 Jan 2024 00:00:00 GMT";
    const LATER: &str = "Tue, 02 Jan 2024 00:00:00 GMT";
    let f = Fixture::new();
    let mut root = Root::open(&f.0).unwrap();
    let name = FeedName::new("test").unwrap();
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.local_addr().unwrap());
    let mut source = source("iptoasn_combined_tsv", "asn", Family::Ipv4);
    source.provider_inputs[0].url = format!("{base}/a");
    source.provider_inputs.push(Input {
        family: Family::Ipv6,
        url: format!("{base}/b"),
        format: "iptoasn_combined_tsv".into(),
    });
    let a = fs::read(f.gzip("a.gz", ROW)).unwrap();
    let b = fs::read(f.gzip("b.gz", "2001:db8::\t2001:db8::f\t64513\tZZ\tOld\n")).unwrap();
    let changed = fs::read(f.gzip("new.gz", "2001:db8::\t2001:db8::f\t64514\tZZ\tNew\n")).unwrap();
    let expected = changed.clone();
    server.set_nonblocking(true).unwrap();
    let serve = std::thread::spawn(move || {
        for (path, validator, status, date, body) in [
            ("a", None, 200, DATE, &a[..]),
            ("b", None, 200, DATE, &b),
            ("a", Some(DATE), 200, LATER, &a),
            ("b", Some(DATE), 304, DATE, &[]),
            ("a", Some(LATER), 304, LATER, &[]),
            ("b", Some(DATE), 200, LATER, &changed),
            ("a", Some(LATER), 200, DATE, &a),
            ("b", Some(LATER), 503, DATE, &[]),
            ("a", Some(LATER), 304, LATER, &[]),
            ("b", Some(LATER), 304, LATER, &[]),
            ("moved", None, 304, LATER, &[]),
        ] {
            let start = std::time::Instant::now();
            let mut stream = loop {
                match server.accept() {
                    Ok((socket, _)) => break socket,
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            && start.elapsed() < Duration::from_secs(30) =>
                    {
                        std::thread::sleep(Duration::from_millis(5))
                    }
                    Err(e) => panic!("missing component request: {e}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut lines = BufReader::new(&stream).lines().map(Result::unwrap);
            assert!(lines.next().unwrap().starts_with(&format!("GET /{path} ")));
            let headers = lines.take_while(|l| !l.is_empty()).collect::<Vec<_>>();
            let conditional = headers
                .iter()
                .filter_map(|s| s.split_once(':'))
                .find(|(k, _)| k.eq_ignore_ascii_case("if-modified-since"))
                .map(|(_, v)| v.trim());
            assert_eq!(conditional, validator);
            write!(stream,"HTTP/1.1 {status} test\r\nLast-Modified: {date}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",body.len()).unwrap();
            stream.write_all(body).unwrap();
        }
    });
    let Outcome::Applied(first) = ingest(&mut root, name, &source).unwrap() else {
        panic!()
    };
    assert!(matches!(ingest(&mut root,name,&source).unwrap(),Outcome::Unchanged(m) if m==first));
    drop(root);
    let mut root = Root::open(&f.0).unwrap();
    let Outcome::Applied(second) = ingest(&mut root, name, &source).unwrap() else {
        panic!()
    };
    assert_eq!(first.inputs[0], second.inputs[0]);
    assert_ne!(first.inputs[1], second.inputs[1]);
    let dir =
        f.0.join("data/providers/test/generations")
            .join(&second.generation);
    assert_eq!(fs::read(dir.join("component1")).unwrap(), expected);
    assert!(matches!(
        ingest(&mut root, name, &source),
        Err(Error::Acquisition(crate::acquire::Error::Fetch(
            crate::fetch::Error::Http(503)
        )))
    ));
    recover(&mut root).unwrap();
    assert!(matches!(ingest(&mut root,name,&source).unwrap(),Outcome::Unchanged(m) if m==second));
    source.provider_inputs[0].url = format!("{base}/moved");
    assert!(matches!(
        ingest(&mut root, name, &source),
        Err(Error::Acquisition(crate::acquire::Error::Fetch(
            crate::fetch::Error::UnexpectedNotModified
        )))
    ));
    serve.join().unwrap();
    assert_eq!(current(&root, name).unwrap().as_ref(), Some(&second));
    recover(&mut root).unwrap();
    fs::write(dir.join("component0"), b"damaged").unwrap();
    source.provider_inputs[0].url = format!("{base}/a");
    assert!(matches!(
        ingest(&mut root, name, &source),
        Err(Error::Recovery(_))
    ));
}

#[test]
fn repeated_bad_component_with_the_same_stamp_stays_isolated() {
    let f = Fixture::new();
    let (mut root, name, inputs, paths) = staged(&f, ROW);
    let old = publish::publish(&mut root, name, "asn", inputs.clone(), &paths, 100).unwrap();
    recovery::finish(&root, name).unwrap();
    for _ in 0..2 {
        stage_body(
            &root,
            name,
            f.gzip("bad.gz", "1.0.0.9\t1.0.0.0\t64513\tZZ\tBroken\n"),
        );
        let error =
            publish::publish(&mut root, name, "asn", inputs.clone(), &paths, 101).unwrap_err();
        assert!(crate::extract::input_failure(&error).is_some());
        recover(&mut root).unwrap();
        assert_eq!(current(&root, name).unwrap().as_ref(), Some(&old));
    }
}

#[test]
fn retirement_preserves_unknown_residue_and_refuses_ambiguous_cleanup() {
    let f = Fixture::new();
    let (mut root, name, inputs, paths) = staged(&f, ROW);
    let first = publish::publish(&mut root, name, "asn", inputs.clone(), &paths, 100).unwrap();
    recovery::finish(&root, name).unwrap();
    stage_body(
        &root,
        name,
        f.gzip("new.gz", "2.0.0.0\t2.0.0.9\t64513\tZZ\tNew\n"),
    );
    let second = publish::publish(&mut root, name, "asn", inputs, &paths, 101).unwrap();
    let old =
        f.0.join("data/providers/test/generations")
            .join(first.generation);
    fs::write(old.join("unowned"), b"preserve").unwrap();
    assert!(recovery::finish(&root, name).is_err());
    assert!(recover(&mut root).is_err());
    assert_eq!(fs::read(old.join("unowned")).unwrap(), b"preserve");
    assert!(old.join("component0").is_file());
    assert!(old.join("ipv4.v4").is_file());
    assert_eq!(open(&root, name).unwrap().unwrap().manifest, second);
}

#[test]
fn damaged_predecessor_cannot_be_replaced_before_retirement_checks() {
    let f = Fixture::new();
    let (mut root, name, inputs, paths) = staged(&f, ROW);
    let first = publish::publish(&mut root, name, "asn", inputs.clone(), &paths, 100).unwrap();
    recovery::finish(&root, name).unwrap();
    stage_body(
        &root,
        name,
        f.gzip("new.gz", "2.0.0.0\t2.0.0.9\t64513\tZZ\tNew\n"),
    );
    let old =
        f.0.join("data/providers/test/generations")
            .join(&first.generation);
    fs::write(old.join("component0"), b"damaged").unwrap();
    assert!(publish::publish(&mut root, name, "asn", inputs, &paths, 101).is_err());
    assert_eq!(current(&root, name).unwrap(), Some(first));
    assert_eq!(fs::read(old.join("component0")).unwrap(), b"damaged");
}
