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
        Err(CachedFailure {
            message: "local storage failed".into(),
            fatal: true,
        }),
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
    assert!(!root.path().join("state/feeds/z/feed.json").exists());
    drop(root);
    fs::remove_dir_all(base).unwrap();
}
