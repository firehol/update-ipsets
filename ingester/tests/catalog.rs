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
    fs::write(f.0.join("runtime.yaml"), "[invalid secret sentinel").unwrap();
    let c = catalog::load(&f.0).unwrap();
    let source = &c.sources[&FeedName::new("feed").unwrap()];
    assert_eq!(source.frequency, Some(0));
    assert_eq!(source.processor[1].args["value"], "column");
    assert_eq!(source.processor[2].args["pattern"], "abc");
    assert_eq!(c.sources[&FeedName::new("static_feed").unwrap()].url, None);
    assert_eq!(
        fs::read_to_string(f.0.join("runtime.yaml")).unwrap(),
        "[invalid secret sentinel"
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
