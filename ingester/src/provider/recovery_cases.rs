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
        let dir = f.0.join("state/providers/test");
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
    let generations = f.0.join("state/providers/test/generations");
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
        f.0.join("state/providers/test/generations")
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
