use super::*;
#[cfg(unix)]
#[test]
#[ignore = "requires a reachable systemd user manager"]
fn transfer_rejects_invalid_outputs_and_bounds_owned_child() {
    use std::os::unix::fs::PermissionsExt;
    let base = std::env::temp_dir().join(format!("artifact-transfer-{}", std::process::id()));
    fs::create_dir(&base).unwrap();
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
    let _cleanup = Cleanup(base.clone());
    let program = base.join("fake-rsync");
    for (index, body, success) in [
        (0, "printf '1.2.3.4\\n' > \"$dest\"", true),
        (1, "exit 0", false),
        (2, "printf '12345678901234567890' > \"$dest\"", false),
        (3, "ln -s /dev/null \"$dest\"", false),
        (4, "exit 23", false),
        (5, "while :; do :; done", false),
    ] {
        let stage = base.join(index.to_string());
        fs::create_dir(&stage).unwrap();
        fs::write(
            &program,
            format!("#!/bin/sh\nfor arg do dest=$arg; done\n{body}\n"),
        )
        .unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
        let started = Instant::now();
        let result = transfer(
            &program,
            "rsync://example.invalid/module",
            "fixture",
            &stage,
            16,
            Duration::from_millis(300),
        );
        assert_eq!(result.is_ok(), success, "case {index}: {result:?}");
        job::recover(&stage).unwrap();
        job::recover(&stage).unwrap();
        assert!(started.elapsed() < Duration::from_secs(5));
        if success {
            assert_eq!(
                fs::metadata(stage.join("buildzone"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
    }
}
#[test]
fn reference_preserves_part_names_and_query_decoding() {
    let (parent, parts) =
        reference("artifact://parent?parts=first%2C+second,,first&parts=ignored").unwrap();
    assert_eq!(parent.as_str(), "parent");
    assert_eq!(parts, ["first", "second", "first"]);
    assert!(reference("artifact://parent?parts=,,").is_err());
    assert!(reference("artifact://parent?parts=%xx").is_err());
    assert!(reference("artifact://../?parts=x").is_err());
}

fn scratch(label: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("artifact-{label}-{}", std::process::id()));
    fs::create_dir(&path).unwrap();
    path
}
fn script(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}
#[test]
fn artifact_crash_child() {
    let Ok(parent) = std::env::var("INGESTER_ARTIFACT_TEST_PARENT") else {
        return;
    };
    let parent = PathBuf::from(parent);
    let _ = transfer(
        &parent.parent().unwrap().join("fake-rsync"),
        "rsync://example.invalid/module",
        "fixture",
        &parent,
        64,
        Duration::from_secs(10),
    );
    panic!("crash checkpoint was not reached");
}
#[test]
#[ignore = "requires a reachable systemd user manager"]
fn supervised_crash_recovery_and_delayed_activation() {
    use std::process::Command;
    let base = scratch("crashes % $literal");
    script(
        &base.join("fake-rsync"),
        "for arg do dest=$arg; done\nprintf '1.2.3.4\\n' > \"$dest\"",
    );
    for point in [
        "journal", "stage", "permit", "started", "stopped", "promoted", "cleaned",
    ] {
        let parent = base.join(point);
        fs::create_dir(&parent).unwrap();
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "acquire::artifact::tests::artifact_crash_child",
                "--nocapture",
            ])
            .env("INGESTER_ARTIFACT_TEST_PARENT", &parent)
            .env("INGESTER_ARTIFACT_CRASH", format!("artifact.{point}"))
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(86), "{point}");
        assert!(parent.join("transfer.json").exists());
        job::recover(&parent).unwrap();
        job::recover(&parent).unwrap();
        assert!(!parent.join("transfer.json").exists());
        assert!(fs::read_dir(&parent)
            .unwrap()
            .all(|e| e.unwrap().file_name() == "buildzone"));
    }
    let parent = base.join("delayed");
    fs::create_dir(&parent).unwrap();
    let job = job::Job::prepare(&parent, "fixture").unwrap();
    job.stop().unwrap();
    let marker = base.join("must-not-exist");
    manager::launch(
        &job,
        Path::new("/usr/bin/touch"),
        &[marker.clone().into_os_string()],
        Duration::from_secs(1),
    )
    .unwrap();
    assert!(!marker.exists());
    job.cleanup().unwrap();
    fs::remove_dir_all(base).unwrap();
}
#[test]
#[ignore = "requires a reachable systemd user manager"]
fn supervised_deadline_covers_descendants_after_main_exit() {
    let base = scratch("tree");
    let program = base.join("forker");
    // The main process exits, leaving a child that would write after the deadline.
    script(&program, "(sleep 2; printf leaked > \"$1\") &\nexit 0");
    let parent = base.join("parent");
    fs::create_dir(&parent).unwrap();
    let marker = base.join("late-write");
    let job = job::Job::prepare(&parent, "fixture").unwrap();
    manager::launch(
        &job,
        &program,
        &[marker.clone().into_os_string()],
        Duration::from_millis(300),
    )
    .unwrap();
    std::thread::sleep(Duration::from_secs(3));
    let result = manager::query(&job).unwrap().outcome().unwrap();
    assert!(!marker.exists(), "descendant escaped runtime bound");
    assert_eq!(result.unwrap().0, "timeout");
    job.cleanup().unwrap();
    fs::remove_dir_all(base).unwrap();
}
#[test]
fn unknown_artifact_staging_is_preserved() {
    let base = scratch("unknown");
    fs::create_dir(base.join("legacy-stage")).unwrap();
    fs::write(base.join("legacy-stage/body"), "retained").unwrap();
    assert!(job::recover(&base).is_err());
    assert!(base.join("legacy-stage/body").exists());
    fs::remove_dir_all(base).unwrap();
}
#[test]
fn cached_artifact_storage_failure_remains_fatal() {
    let base = scratch("cached");
    let mut root = Root::open(&base).unwrap();
    let parent = FeedName::new("parent").unwrap();
    let mut catalog = Catalog::default();
    catalog.artifacts.insert(
        parent,
        crate::catalog::Artifact {
            kind: "dronebl_buildzone".into(),
            frequency: 1,
            max_download_size: 64,
            rsync_url: None,
        },
    );
    let source = Source {
        url: Some("artifact://parent?parts=x".into()),
        ..Source::default()
    };
    let mut session = Session::default();
    session.parents.insert(
        parent,
        Err(CachedFailure::Storage("local storage failed".into())),
    );
    for name in ["a", "b"] {
        assert!(session
            .fetch(
                &mut root,
                &catalog,
                FeedName::new(name).unwrap(),
                &source,
                None
            )
            .unwrap_err()
            .requires_recovery());
    }
    drop(root);
    fs::remove_dir_all(base).unwrap();
}

#[test]
#[ignore = "requires a reachable systemd user manager"]
fn supervised_ownership_mismatch_preserves_staging_and_unit() {
    use std::process::Command;
    let base = scratch("foreign");
    let job = job::Job::prepare(&base, "fixture").unwrap();
    let status = Command::new("systemd-run")
        .args([
            "--user",
            "--quiet",
            "--service-type=exec",
            "--remain-after-exit",
        ])
        .arg(format!("--unit={}", job.unit()))
        .arg("--description=artifact ownership test fixture")
        .args(["--", "/usr/bin/true"])
        .status()
        .unwrap();
    assert!(status.success());
    assert!(job::recover(&base).is_err());
    assert!(job.stage().exists());
    assert!(base.join("transfer.json").exists());
    let properties = Command::new("systemctl")
        .args([
            "--user",
            "show",
            "-p",
            "Description,ActiveState",
            &job.unit(),
        ])
        .output()
        .unwrap();
    let properties = String::from_utf8(properties.stdout).unwrap();
    assert!(properties.contains("Description=artifact ownership test fixture"));
    assert!(properties.contains("ActiveState=active"));
    // This test created and verified the exact fixture unit; recovery refused it.
    assert!(Command::new("systemctl")
        .args(["--user", "stop", &job.unit()])
        .status()
        .unwrap()
        .success());
    job::recover(&base).unwrap();
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn artifact_storage_failure_stops_later_feed() {
    use std::process::Command;
    if std::env::var_os("INGESTER_ARTIFACT_STORAGE_TEST").is_none() {
        assert!(Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "acquire::artifact::tests::artifact_storage_failure_stops_later_feed"
            ])
            .env("INGESTER_ARTIFACT_STORAGE_TEST", "1")
            .env("DRONEBL_RSYNC_PASSWORD", "fixture")
            .status()
            .unwrap()
            .success());
        return;
    }
    let base = scratch("storage");
    let mut root = Root::open(&base).unwrap();
    fs::write(root.path().join("spool/artifacts"), "blocked directory").unwrap();
    let mut catalog = Catalog::default();
    catalog.artifacts.insert(
        FeedName::new("parent").unwrap(),
        crate::catalog::Artifact {
            kind: "dronebl_buildzone".into(),
            frequency: 1,
            max_download_size: 64,
            rsync_url: Some("rsync://example.invalid/module".into()),
        },
    );
    catalog.sources.insert(
        FeedName::new("a").unwrap(),
        Source {
            url: Some("artifact://parent?parts=x".into()),
            ipv: Some("ipv4".into()),
            ..Source::default()
        },
    );
    catalog.sources.insert(
        FeedName::new("z").unwrap(),
        Source {
            static_entries: vec!["1.2.3.4".into()],
            ipv: Some("ipv4".into()),
            ..Source::default()
        },
    );
    let summary = crate::pass::run(&mut root, &catalog, &mut Vec::new(), &mut Vec::new());
    assert_eq!(summary.failed, 1);
    assert_eq!(summary.unavailable, 1);
    assert_eq!(summary.applied, 0);
    assert!(!root.path().join("spool/inbox/z").exists());
    assert!(!root.path().join("data/feeds/z/metadata.json").exists());
    drop(root);
    fs::remove_dir_all(base).unwrap();
}

fn family() -> (FeedName, Catalog) {
    let parent = FeedName::new("parent").unwrap();
    let mut catalog = Catalog::default();
    catalog.artifacts.insert(
        parent,
        Artifact {
            kind: "dronebl_buildzone".into(),
            frequency: 60,
            max_download_size: 128,
            rsync_url: Some("rsync://example.invalid/module".into()),
        },
    );
    for name in ["first", "second"] {
        let source = Source {
            url: Some(format!("artifact://parent?parts={name}")),
            ipv: Some("ipv4".into()),
            ..Source::default()
        };
        assert_eq!(Session::parent(&source).unwrap(), Some(parent));
        catalog.sources.insert(FeedName::new(name).unwrap(), source);
    }
    (parent, catalog)
}

fn fake_download(root: &Root, parent: FeedName, config: &Artifact) -> Session {
    let mut session = Session::scheduled(root, parent, config).unwrap();
    session
        .raw(parent, config, || {
            let raw = spool(root, parent)?.join("buildzone");
            fs::write(
                &raw,
                b"$DATASET x first\n192.0.2.1\n$DATASET x second\n192.0.2.4/30\n",
            )?;
            File::open(&raw)?.sync_all()?;
            Ok(raw)
        })
        .unwrap();
    session
}

#[test]
fn interrupted_fanout_replays_one_parent_and_settles_each_child_once() {
    let (parent, catalog) = family();
    let config = &catalog.artifacts[&parent];
    let first = FeedName::new("first").unwrap();
    let second = FeedName::new("second").unwrap();
    if let Some(base) = std::env::var_os("INGESTER_FANOUT_TEST_ROOT") {
        let mut root = Root::open(Path::new(&base)).unwrap();
        let mut session = fake_download(&root, parent, config);
        assert!(matches!(
            session
                .fetch(&mut root, &catalog, first, &catalog.sources[&first], None)
                .unwrap(),
            Outcome::Accepted { .. }
        ));
        // Leave the first child in its durable inbox and the second unstarted.
        std::process::exit(86);
    }
    let base = scratch("fanout");
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "acquire::artifact::tests::interrupted_fanout_replays_one_parent_and_settles_each_child_once"])
        .env("INGESTER_FANOUT_TEST_ROOT", &base)
        .status().unwrap();
    assert_eq!(status.code(), Some(86));
    let mut root = Root::open(&base).unwrap();
    for _ in 0..2 {
        store::recover(&mut root, &catalog, &mut io::sink()).unwrap();
    }
    let previous = store::state(&root, first).unwrap().unwrap();
    assert_eq!(previous.addresses, 1);
    assert!(store::state(&root, second).unwrap().is_none());
    let mut session = Session::scheduled(&root, parent, config).unwrap();
    session
        .raw(parent, config, || panic!("duplicate transfer"))
        .unwrap();
    assert!(matches!(
        session
            .fetch(
                &mut root,
                &catalog,
                first,
                &catalog.sources[&first],
                Some(&previous.receipt)
            )
            .unwrap(),
        Outcome::Unchanged
    ));
    assert!(matches!(
        session
            .fetch(&mut root, &catalog, second, &catalog.sources[&second], None)
            .unwrap(),
        Outcome::Accepted { .. }
    ));
    let state = store::apply(
        &mut root,
        second,
        &catalog.sources[&second],
        &mut io::sink(),
    )
    .unwrap();
    assert_eq!(state.addresses, 4);
    session.finish_round(&root, parent).unwrap();

    let mut next = Session::scheduled(&root, parent, config).unwrap();
    let mut attempts = 0;
    for _ in 0..2 {
        let failure = next.raw(parent, config, || {
            attempts += 1;
            Err(Error::ArtifactUnavailable("fixture failure".into()))
        });
        assert!(matches!(failure, Err(Error::ArtifactUnavailable(_))));
    }
    assert_eq!(attempts, 1);
    next.finish_round(&root, parent).unwrap();
    assert_eq!(
        store::state(&root, first).unwrap().unwrap().receipt.stamp,
        previous.receipt.stamp
    );
    drop(root);
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn fanout_rejects_modified_body_and_never_reuses_another_upstream() {
    let (parent, mut catalog) = family();
    let config = catalog.artifacts.get_mut(&parent).unwrap();
    let base = scratch("fanout-identity");
    let root = Root::open(&base).unwrap();
    drop(fake_download(&root, parent, config));
    let directory = spool(&root, parent).unwrap();
    assert!(job::Job::prepare(&directory, "fixture").is_err());
    let raw = directory.join("buildzone");
    let mut bytes = fs::read(&raw).unwrap();
    bytes[0] ^= 1;
    fs::write(&raw, &bytes).unwrap();
    assert!(Session::scheduled(&root, parent, config).is_err());
    assert!(directory.join("fanout.json").exists());
    bytes[0] ^= 1;
    fs::write(&raw, &bytes).unwrap();
    config.rsync_url = Some("rsync://example.invalid/replacement".into());
    let mut changed = Session::scheduled(&root, parent, config).unwrap();
    assert!(matches!(
        changed.raw(parent, config, || Err(Error::MissingEnvironment)),
        Err(Error::MissingEnvironment)
    ));
    assert_eq!(fs::read(&raw).unwrap(), bytes);
    drop(root);
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn missing_environment_survives_parent_cache() {
    let (parent, catalog) = family();
    let mut session = Session::default();
    for attempt in 0..2 {
        assert!(matches!(
            session.raw(parent, &catalog.artifacts[&parent], || {
                assert_eq!(attempt, 0);
                Err(Error::MissingEnvironment)
            }),
            Err(Error::MissingEnvironment)
        ));
    }
}
