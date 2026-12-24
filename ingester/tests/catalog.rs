use iprange_livedb::FeedName;
use std::{
    fs,
    path::PathBuf,
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
};
use update_ipsets_ingester::catalog;

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "ingester-catalog-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        fs::create_dir(path.join("sources")).unwrap();
        fs::create_dir(path.join("merges")).unwrap();
        Self(path)
    }
    fn source(&self, text: &str) {
        fs::write(self.0.join("sources/a.yaml"), text).unwrap();
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
#[test]
fn real_catalog_and_cli() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../configs/firehol");
    let result = catalog::load(&root).unwrap();
    assert_eq!((result.sources.len(), result.merges.len()), (341, 13));
    let dshield = &result.sources[&FeedName::new("dshield").unwrap()];
    assert_eq!(dshield.history, [1440, 10080, 43200]);
    assert_eq!(dshield.ipv.as_deref(), Some("ipv4"));
    let out = Command::new(env!("CARGO_BIN_EXE_update-ipsets-ingester"))
        .args(["check-catalog", "--config"])
        .arg(root)
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(out.stdout, b"Catalog valid: 341 sources, 13 merges\n");
    assert!(out.stderr.is_empty());
}
#[test]
fn optional_fields_and_processor_forms_are_preserved() {
    let f = Fixture::new();
    f.source("sources:\n  static_feed: {}\n  feed:\n    frequency: 0\n    url: artifact://example\n    processor:\n      - remove_comments\n      - select: column\n      - transform: {pattern: abc, replacement: def}\n    unknown: {nested: [1, 2]}\n");
    fs::write(
        f.0.join("runtime.yaml"),
        "runtime: {unrelated: secret-sentinel}",
    )
    .unwrap();
    let c = catalog::load(&f.0).unwrap();
    let source = &c.sources[&FeedName::new("feed").unwrap()];
    assert_eq!(source.frequency, Some(0));
    assert_eq!(source.processor[1].args["value"], "column");
    assert_eq!(source.processor[2].args["pattern"], "abc");
    assert_eq!(c.sources[&FeedName::new("static_feed").unwrap()].url, None);
    assert_eq!(
        fs::read_to_string(f.0.join("runtime.yaml")).unwrap(),
        "runtime: {unrelated: secret-sentinel}"
    );
}
#[test]
fn later_sorted_file_replaces_entire_record() {
    let f = Fixture::new();
    f.source("sources: {feed: {url: 'https://example.invalid', frequency: 60}}\n");
    fs::create_dir(f.0.join("sources/z")).unwrap();
    fs::write(
        f.0.join("sources/z/b.yaml"),
        "sources: {feed: {frequency: 0}}\n",
    )
    .unwrap();
    let c = catalog::load(&f.0).unwrap();
    let s = &c.sources[&FeedName::new("feed").unwrap()];
    assert_eq!(s.frequency, Some(0));
    assert_eq!(s.url, None);
}
#[test]
fn invalid_documents_fail_without_echoing_values() {
    for text in [
        "sources: [",
        "sources: {Bad: {}}",
        "sources: {feed: {frequency: secret_sentinel}}",
        "sources: {feed: {processor: [{a: x, b: y}]}}",
        "unrelated: {}",
    ] {
        let f = Fixture::new();
        f.source(text);
        let e = catalog::load(&f.0).unwrap_err();
        assert_eq!(e.path, f.0.join("sources/a.yaml"));
        assert!(!e.to_string().contains("secret_sentinel"));
    }
}
#[test]
fn signed_merge_inputs_are_retained_and_validated() {
    let f = Fixture::new();
    let path = f.0.join("merges/a.yaml");
    fs::write(
        &path,
        "merges: {combined: {sources: [a, b], exclude: [c], frequency: 5}}\n",
    )
    .unwrap();
    let c = catalog::load(&f.0).unwrap();
    let m = &c.merges[&FeedName::new("combined").unwrap()];
    assert_eq!(m.sources, ["a", "b"]);
    assert_eq!(m.exclude, ["c"]);
    fs::write(&path, "merges: {combined: {exclude: ['../bad']}}\n").unwrap();
    assert_eq!(
        catalog::load(&f.0).unwrap_err().reason,
        "invalid SDK feed name"
    );
}
#[test]
fn missing_directory_and_cli_usage_fail() {
    let f = Fixture::new();
    assert!(catalog::load(&f.0.join("absent")).is_err());
    let binary = env!("CARGO_BIN_EXE_update-ipsets-ingester");
    assert_eq!(
        Command::new(binary).output().unwrap().status.code(),
        Some(2)
    );
    assert_eq!(
        Command::new(binary)
            .args(["check-catalog", "--config"])
            .arg(f.0.join("absent"))
            .output()
            .unwrap()
            .status
            .code(),
        Some(1)
    );
}
#[cfg(unix)]
#[test]
fn closed_output_pipe_does_not_kill_checker() {
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;
    let f = Fixture::new();
    let (writer, reader) = UnixStream::pair().unwrap();
    drop(reader);
    let writer: OwnedFd = writer.into();
    let out = Command::new(env!("CARGO_BIN_EXE_update-ipsets-ingester"))
        .args(["check-catalog", "--config"])
        .arg(&f.0)
        .stdout(std::process::Stdio::from(writer))
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(out.stderr.is_empty());
}

#[test]
fn processor_scalar_spellings_and_mixed_sections() {
    let f = Fixture::new();
    f.source("sources: {feed: {processor: [{select: 1e3}, {select: TRUE}, {csv_column: {index: 01, flag: false}}]}}\nmerges: {combined: {sources: [feed]}}\n");
    let c = catalog::load(&f.0).unwrap();
    assert_eq!(c.merges.len(), 1);
    let p = &c.sources[&FeedName::new("feed").unwrap()].processor;
    assert_eq!(p[0].args["value"], "1e3");
    assert_eq!(p[1].args["value"], "TRUE");
    assert_eq!(p[2].args["index"], "01");
    assert_eq!(p[2].args["flag"], "false");
}

#[test]
fn scalar_aliases_keep_spelling_after_unicode_text() {
    let f = Fixture::new();
    f.source("note: café\narg: &arg 0x10\nsources: {feed: {processor: [{select: *arg}, {select: '1e3'}, {select: 01}, {select: !!int '1'}]}}\n");
    let c = catalog::load(&f.0).unwrap();
    let p = &c.sources[&FeedName::new("feed").unwrap()].processor;
    assert_eq!(p[0].args["value"], "0x10");
    assert_eq!(p[1].args["value"], "1e3");
    assert_eq!(p[2].args["value"], "01");
    assert_eq!(p[3].args["value"], "1");
}

#[test]
fn null_processor_arguments_keep_go_scalar_spelling() {
    let f = Fixture::new();
    f.source("sources: {feed: {processor: [{select: null}, {select: ~}, {select: {pattern: null, replacement: ''}}]}}\n");
    let c = catalog::load(&f.0).unwrap();
    let p = &c.sources[&FeedName::new("feed").unwrap()].processor;
    assert_eq!(p[0].args["value"], "null");
    assert_eq!(p[1].args["value"], "~");
    assert_eq!(p[2].args["pattern"], "null");
    assert_eq!(p[2].args["replacement"], "");
}

#[test]
fn acquisition_fields_and_optional_artifacts_are_retained() {
    let fixture = Fixture::new();
    fixture.source("sources:\n  feed:\n    static: ['1.2.3.4']\n    use: [bogons]\n    format: baseline\n    attributes:\n      no_if_modified_since: false\n      downloader: curl\n      downloader_options: \"--header 'X-Test: value'\"\n");
    fs::create_dir(fixture.0.join("artifacts")).unwrap();
    fs::write(fixture.0.join("artifacts/a.yaml"),"artifacts:\n  fixture:\n    type: dronebl_buildzone\n    frequency: 60\n    max_download_size: 1234\n    rsync_url: rsync://example.invalid/module\n").unwrap();
    let catalog = catalog::load(&fixture.0).unwrap();
    let source = &catalog.sources[&FeedName::new("feed").unwrap()];
    assert_eq!(source.static_entries, ["1.2.3.4"]);
    assert_eq!(source.roles, ["bogons"]);
    assert_eq!(source.attributes["no_if_modified_since"], "false");
    assert_eq!(
        catalog.artifacts[&FeedName::new("fixture").unwrap()].max_download_size,
        1234
    );
    fixture
        .source("sources:\n  feed:\n    static: ['1.2.3.4']\n    url: https://example.invalid\n");
    assert!(catalog::load(&fixture.0).is_err());
}

#[test]
fn catalog_pass_accounts_static_unavailable_and_provider_inputs() {
    let fixture = Fixture::new();
    fixture.source("sources:\n  a_static:\n    ipv: ipv4\n    static: [192.0.2.1]\n    frequency: 60\n  b_missing:\n    ipv: ipv4\n    url: 'https://example.invalid/${INGESTER_TEST_MISSING_CREDENTIAL}'\n    frequency: 60\n  c_provider:\n    ipv: ipv4\n    url: 'https://example.invalid/provider'\n    use: [asn]\n    frequency: 60\n");
    let root = fixture.0.join("root");
    fs::create_dir(&root).unwrap();
    for wanted in ["a_static: applied", "a_static: unchanged"] {
        let result = Command::new(env!("CARGO_BIN_EXE_update-ipsets-ingester"))
            .args(["catalog-pass", "--config"])
            .arg(&fixture.0)
            .arg("--root")
            .arg(&root)
            .env_remove("INGESTER_TEST_MISSING_CREDENTIAL")
            .output()
            .unwrap();
        assert!(!result.status.success());
        let stdout = String::from_utf8(result.stdout).unwrap();
        let stderr = String::from_utf8(result.stderr).unwrap();
        assert!(stdout.contains(wanted), "{stdout}\n{stderr}");
        assert!(stdout.contains("b_missing: unavailable"));
        assert!(stdout.contains("c_provider: failed"));
        assert!(
            stderr.contains("unavailable=1, failed=1, outside_scope=0"),
            "{stderr}"
        );
    }
}

#[test]
fn malformed_document_is_quarantined_without_blocking_other_feeds() {
    let fixture = Fixture::new();
    fixture.source("sources:\n  a_invalid:\n    ipv: ipv4\n    static: [not-json]\n    frequency: 60\n    processor:\n      - json_path:\n          path: '$.values[*]'\n  b_good:\n    ipv: ipv4\n    static: [192.0.2.1]\n    frequency: 60\n");
    let root = fixture.0.join("root");
    fs::create_dir(&root).unwrap();
    let run = |command: &str| {
        Command::new(env!("CARGO_BIN_EXE_update-ipsets-ingester"))
            .args([command, "--config"])
            .arg(&fixture.0)
            .arg("--root")
            .arg(&root)
            .output()
            .unwrap()
    };
    let pass = run("catalog-pass");
    assert!(!pass.status.success());
    let output = String::from_utf8(pass.stdout).unwrap();
    assert!(
        output.contains("a_invalid: failed: input quarantined"),
        "{output}"
    );
    assert!(output.contains("b_good: applied"));
    assert!(!root.join("spool/inbox/a_invalid").exists());
    let quarantine = root.join("data/feeds/a_invalid/quarantine");
    let records: Vec<_> = fs::read_dir(&quarantine).unwrap().collect();
    assert_eq!(records.len(), 1);
    assert_eq!(
        fs::read(records[0].as_ref().unwrap().path().join("body")).unwrap(),
        b"not-json\n"
    );
    assert!(run("recover").status.success());
    assert!(root.join("data/feeds/b_good/metadata.json").exists());
    assert!(!run("catalog-pass").status.success());
    assert_eq!(fs::read_dir(quarantine).unwrap().count(), 1);
}

#[test]
fn json_depth_rejection_is_explicit_and_remains_visible_when_deduplicated() {
    let fixture = Fixture::new();
    let body = format!("{}0{}", "[".repeat(128), "]".repeat(128));
    fixture.source(&format!("sources:\n  depth:\n    ipv: ipv4\n    frequency: 60\n    static: [{}]\n    processor:\n      - json_path:\n          path: '$.missing'\n", serde_json::to_string(&body).unwrap()));
    let root = fixture.0.join("root");
    fs::create_dir(&root).unwrap();
    for _ in 0..2 {
        let output = Command::new(env!("CARGO_BIN_EXE_update-ipsets-ingester"))
            .args(["ingest-once", "--config"])
            .arg(&fixture.0)
            .arg("--root")
            .arg(&root)
            .args(["--feed", "depth"])
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8(output.stderr)
            .unwrap()
            .contains("JSON nesting exceeds 127 containers"));
    }
    let records: Vec<_> = fs::read_dir(root.join("data/feeds/depth/quarantine"))
        .unwrap()
        .collect();
    assert_eq!(records.len(), 1);
    let reason =
        fs::read_to_string(records[0].as_ref().unwrap().path().join("reason.json")).unwrap();
    assert!(reason.contains("JSON nesting exceeds 127 containers"));
}

#[cfg(unix)]
#[test]
fn acquisition_storage_failure_stops_later_feed_before_inbox_publication() {
    use iprange_livedb::FeedName;
    use update_ipsets_ingester::{
        catalog::{Catalog, Source},
        layout::Root,
        pass,
    };
    let fixture = Fixture::new();
    let mut root = Root::open(&fixture.0).unwrap();
    std::os::unix::fs::symlink("a", root.path().join("spool/fetch/a")).unwrap();
    let mut catalog = Catalog::default();
    for name in ["a", "z"] {
        catalog.sources.insert(
            FeedName::new(name).unwrap(),
            Source {
                static_entries: vec!["1.2.3.4".into()],
                ipv: Some("ipv4".into()),
                ..Source::default()
            },
        );
    }
    let summary = pass::run(&mut root, &catalog, &mut Vec::new(), &mut Vec::new());
    assert_eq!(summary.failed, 1);
    assert_eq!(summary.unavailable, 1);
    assert_eq!(summary.applied, 0);
    assert!(!root.path().join("spool/inbox/a").exists());
    assert!(!root.path().join("spool/inbox/z").exists());
    assert!(!root.path().join("data/feeds/z/metadata.json").exists());
}

#[test]
fn provider_components_retain_family_and_legacy_url() {
    let f = Fixture::new();
    f.source("sources:\n  provider:\n    use: [asn]\n    url: https://example.invalid/legacy\n    format: iptoasn_combined_tsv\n    provider_inputs:\n      - {family: both, url: 'https://example.invalid/combined', format: iptoasn_combined_tsv}\n");
    let c = catalog::load(&f.0).unwrap();
    let source = &c.sources[&FeedName::new("provider").unwrap()];
    assert_eq!(
        source.url.as_deref(),
        Some("https://example.invalid/legacy")
    );
    assert_eq!(source.provider_inputs.len(), 1);
    assert_eq!(
        source.provider_inputs[0].family,
        update_ipsets_ingester::provider::Family::Both
    );
}

#[test]
fn invalid_provider_components_fail_without_echoing_urls() {
    for extra in [
        "use: [asn]\n    url: 'ftp://example.invalid/secret_sentinel'\n    format: iptoasn_combined_tsv",
        "use: [geoip]\n    provider_inputs: [{family: both, url: 'https://example.invalid/secret_sentinel', format: ip2location_country_zip}]",
        "use: [asn]\n    provider_inputs: [{family: both, url: 'file:///secret_sentinel', format: iptoasn_combined_tsv}]",
        "use: [geoip]\n    provider_inputs: [{family: both, url: 'https://example.invalid/secret_sentinel', format: iptoasn_combined_tsv}]",
        "provider_inputs: [{family: ipv4, url: 'https://example.invalid/secret_sentinel', format: iptoasn_combined_tsv}]",
        "use: [asn]\n    provider_inputs: [{family: both, url: 'https://example.invalid/secret_sentinel', format: iptoasn_combined_tsv}, {family: ipv6, url: 'https://example.invalid', format: iptoasn_combined_tsv}]",
    ] {
        let f = Fixture::new();
        f.source(&format!("sources:\n  provider:\n    {extra}\n"));
        let error = catalog::load(&f.0).unwrap_err();
        assert!(!error.to_string().contains("secret_sentinel"));
    }
}

#[test]
fn runtime_policy_is_loaded_once_and_drives_merge_warnings() {
    use update_ipsets_ingester::merge::{Composition, Health, Observation};
    let f = Fixture::new();
    f.source("sources: {a: {category: local}, b: {category: other}}\nmerges: {m: {sources: [b], exclude: [a]}}\n");
    let path = f.0.join("runtime.yaml");
    fs::write(&path,"runtime:\n  token: secret-sentinel\n  feed_health_archival_threshold_minutes: 8\n  feed_health_single_observation_grace_minutes: 15\n  feed_health_category_thresholds:\n    local: {healthy_cadence_minutes: 2, risky_cadence_minutes: 5}\n").unwrap();
    fs::write(f.0.join("categories.yaml"), "categories: {other: {}}").unwrap();
    assert!(catalog::load(&f.0).is_err());
    fs::write(
        f.0.join("categories.yaml"),
        "categories: {local: {}, other: {}}",
    )
    .unwrap();
    let c = catalog::load(&f.0).unwrap();
    assert!(!format!("{c:?}").contains("secret-sentinel"));
    fs::write(&path, "[broken secret-sentinel").unwrap();
    let a = FeedName::new("a").unwrap();
    let m = FeedName::new("m").unwrap();
    let mut obs = Observation {
        enabled: true,
        usable: true,
        updates: 2,
        entries: 1,
        last_change: 1000,
        failure_since: None,
    };
    let evaluate = |o: Observation, now| {
        Composition::evaluate(m, &c.merges[&m], |n| Ok(c.merge_input(n, o, now))).unwrap()
    };
    assert!(evaluate(obs, 1599).warnings.is_empty());
    assert_eq!(evaluate(obs, 1600).warnings[0].health, Health::Unmaintained);
    obs.updates = 1;
    assert!(evaluate(obs, 1600).warnings.is_empty());
    obs.failure_since = Some(1500);
    assert_eq!(evaluate(obs, 1600).warnings[0].health, Health::Failing);
    assert_eq!(evaluate(obs, 2380).warnings[0].health, Health::Archived);
    assert_eq!(c.merge_input(a, obs, 2379).health, Health::Failing);
    assert!(catalog::load(&f.0).is_err());
}
#[test]
fn invalid_runtime_never_echoes_values() {
    let f = Fixture::new();
    f.source("sources: {feed: {}}");
    let path = f.0.join("runtime.yaml");
    for text in ["[secret-sentinel", "runtime: {feed_health_default_risky_cadence_minutes: secret-sentinel}", "runtime: {token: secret-sentinel, feed_health_single_observation_grace_minutes: 0}", "runtime: {feed_health_category_thresholds: {secret-sentinel: {healthy_cadence_minutes: 3, risky_cadence_minutes: 1}}}"]{
 fs::write(&path,text).unwrap();
 let out=Command::new(env!("CARGO_BIN_EXE_update-ipsets-ingester")).args(["check-catalog","--config"]).arg(&f.0).output().unwrap();
 assert!(!out.status.success());
 assert!(out.stdout.is_empty());
 let error=String::from_utf8(out.stderr).unwrap();assert!(error.contains("runtime.yaml"));assert!(!error.contains("secret-sentinel"));
 }
}

#[test]
fn publication_batch_size_defaults_to_one_and_rejects_invalid_sizes() {
    let f = Fixture::new();
    f.source("sources: {a: {}}");
    let path = f.0.join("runtime.yaml");
    assert_eq!(catalog::load(&f.0).unwrap().health.commit_batch_size, 1);
    for value in ["0", "-1", "1.5", "bad"] {
        fs::write(&path, format!("runtime: {{commit_batch_size: {value}}}")).unwrap();
        assert!(catalog::load(&f.0).is_err());
    }
    fs::write(path, "runtime: {commit_batch_size: 12}").unwrap();
    assert_eq!(catalog::load(&f.0).unwrap().health.commit_batch_size, 12);
}
