use super::*;
use std::path::PathBuf;
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        static ID: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!(
            "provider-mmdb-{}-{}",
            std::process::id(),
            ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&p).unwrap();
        Self(p)
    }
    fn root(&self) -> Root {
        Root::open(&self.0).unwrap()
    }
    fn assert_clean(&self) {
        let path = self.0.join("spool/work/providers/test");
        assert_eq!(fs::read_dir(path).unwrap().count(), 0);
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn text(value: &str) -> Vec<u8> {
    let mut out = Vec::new();
    if value.len() < 29 {
        out.push(0x40 | value.len() as u8);
    } else {
        out.extend([0x5d, (value.len() - 29) as u8]);
    }
    out.extend(value.as_bytes());
    out
}
fn uint(value: u32) -> Vec<u8> {
    let mut out = vec![0xc4];
    out.extend(value.to_be_bytes());
    out
}
fn small(value: u16) -> Vec<u8> {
    let mut out = vec![0xa2];
    out.extend(value.to_be_bytes());
    out
}
fn map(values: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let mut out = vec![0xe0 | values.len() as u8];
    for (k, v) in values {
        out.extend(text(k));
        out.extend(v);
    }
    out
}
pub(super) fn database(ipv6: bool) -> Vec<u8> {
    let mut data = if ipv6 {
        vec![0, 0, 1, 0, 0, 17]
    } else {
        vec![0, 0, 17, 0, 0, 1]
    };
    data.extend([0; 16]);
    data.extend(map(&[
        ("autonomous_system_number", uint(64512)),
        (
            "autonomous_system_organization",
            text("  Example Organization  "),
        ),
    ]));
    data.extend(b"\xab\xcd\xefMaxMind.com");
    data.extend(map(&[
        ("binary_format_major_version", small(2)),
        ("binary_format_minor_version", small(0)),
        ("build_epoch", vec![0, 2]),
        ("database_type", text("GeoLite2-ASN")),
        ("description", map(&[])),
        ("ip_version", small(if ipv6 { 6 } else { 4 })),
        ("languages", vec![0, 4]),
        ("node_count", uint(1)),
        ("record_size", small(24)),
    ]));
    data
}
#[test]
fn both_families_keep_exact_names_and_cleanup() {
    for ipv6 in [false, true] {
        let fixture = Fixture::new();
        let mut root = fixture.root();
        let mut rows = Vec::new();
        let input = database(ipv6);
        maxminddb::Reader::from_source(input.as_slice()).unwrap();
        let mut remaining = input.len() as u64;
        let count = scan(
            &mut root,
            FeedName::new("test").unwrap(),
            input.as_slice(),
            &mut remaining,
            &CancellationToken::new(),
            |f, lo, hi, asn, name| {
                rows.push((f, lo, hi, asn, name.to_owned()));
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(count, 1);
        assert_eq!(remaining, 0);
        assert_eq!(rows[0].3, 64512);
        assert_eq!(rows[0].4, "  Example Organization  ");
        if ipv6 {
            assert_eq!(
                (rows[0].0, rows[0].1, rows[0].2),
                (Family::Ipv6, 1u128 << 127, u128::MAX)
            );
        } else {
            assert_eq!(
                (rows[0].0, rows[0].1, rows[0].2),
                (Family::Ipv4, 0, 0x7fffffff)
            );
        }
        fixture.assert_clean();
    }
}
#[test]
fn rejected_and_cancelled_reads_release_owned_file() {
    let fixture = Fixture::new();
    let mut root = fixture.root();
    let provider = FeedName::new("test").unwrap();
    for bytes in [b"broken".to_vec(), database(false)] {
        let mut remaining = 2;
        assert!(scan(
            &mut root,
            provider,
            bytes.as_slice(),
            &mut remaining,
            &CancellationToken::new(),
            |_, _, _, _, _| Ok(())
        )
        .is_err());
        fixture.assert_clean();
    }
    let mut remaining = 10000;
    assert!(scan(
        &mut root,
        provider,
        b"broken".as_slice(),
        &mut remaining,
        &CancellationToken::new(),
        |_, _, _, _, _| Ok(())
    )
    .is_err());
    fixture.assert_clean();
    let token = CancellationToken::new();
    token.cancel();
    let error = scan(
        &mut root,
        provider,
        database(false).as_slice(),
        &mut remaining,
        &token,
        |_, _, _, _, _| Ok(()),
    )
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    fixture.assert_clean();
}
#[test]
fn sink_failure_drops_mapping_before_cleanup() {
    let fixture = Fixture::new();
    let mut root = fixture.root();
    let mut remaining = 10000;
    let error = scan(
        &mut root,
        FeedName::new("test").unwrap(),
        database(false).as_slice(),
        &mut remaining,
        &CancellationToken::new(),
        |_, _, _, _, _| Err(io::Error::new(io::ErrorKind::StorageFull, "injected")),
    )
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::StorageFull);
    fixture.assert_clean();
}
#[test]
fn io_and_mapping_failures_remain_operational() {
    for error in [
        maxminddb::MaxMindDbError::Io(io::Error::from(io::ErrorKind::PermissionDenied)),
        maxminddb::MaxMindDbError::Mmap(io::Error::from(io::ErrorKind::OutOfMemory)),
    ] {
        let error = decode_error(error);
        assert!(matches!(
            error.kind(),
            io::ErrorKind::PermissionDenied | io::ErrorKind::OutOfMemory
        ));
        assert!(crate::extract::input_failure(&error).is_none());
    }
}

// Shared no-data children amplify traversal without consuming output budgets.
fn empty_dag(depth: u32) -> Vec<u8> {
    let template = database(false);
    let marker = template
        .windows(14)
        .position(|w| w == b"\xab\xcd\xefMaxMind.com")
        .unwrap();
    let mut metadata = template[marker..].to_vec();
    let key = text("node_count");
    let at = metadata.windows(key.len()).position(|w| w == key).unwrap() + key.len();
    metadata[at..at + 5].copy_from_slice(&uint(depth));
    let mut out = Vec::new();
    for n in 1..=depth {
        let bytes = n.to_be_bytes();
        out.extend(&bytes[1..]);
        out.extend(&bytes[1..]);
    }
    out.extend([0; 16]);
    out.extend(metadata);
    out
}
#[test]
fn shared_empty_subtrees_amplify_work_without_output() {
    for depth in [8, 16] {
        let data = empty_dag(depth);
        assert!(data.len() < 512);
        let reader = maxminddb::Reader::from_source(data).unwrap();
        let mut seen = 0;
        for result in reader
            .networks(maxminddb::WithinOptions::default().include_networks_without_data())
            .unwrap()
        {
            assert!(!result.unwrap().has_data());
            seen += 1;
        }
        assert_eq!(seen, 1 << depth);
    }
}

#[test]
fn cancellation_is_observed_inside_no_data_expansion() {
    let fixture = Fixture::new();
    let mut root = fixture.root();
    let polls = std::sync::Arc::new(AtomicU64::new(0));
    let observed = polls.clone();
    let token = CancellationToken::from_poll(std::sync::Arc::new(move || {
        observed.fetch_add(1, Ordering::Relaxed) >= 100
    }));
    let mut remaining = 10000;
    let error = scan(
        &mut root,
        FeedName::new("test").unwrap(),
        empty_dag(30).as_slice(),
        &mut remaining,
        &token,
        |_, _, _, _, _| panic!("no data expected"),
    )
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    assert_eq!(polls.load(Ordering::Relaxed), 101);
    fixture.assert_clean();
}

#[test]
fn preflight_accepts_exact_limit_and_rejects_next_terminal() {
    let reader = maxminddb::Reader::from_source(empty_dag(8)).unwrap();
    let token = CancellationToken::new();
    assert_eq!(preflight(&reader, &token, 256).unwrap(), 256);
    let error = preflight(&reader, &token, 255).unwrap_err();
    assert_eq!(
        crate::extract::input_failure(&error),
        Some("provider MMDB traversal limit")
    );
    assert!(preflight(&reader, &token, 0).is_err());
}

#[test]
#[ignore = "exercise production traversal limit in release mode"]
fn production_traversal_limit_rejects_before_output() {
    let fixture = Fixture::new();
    let mut root = fixture.root();
    let mut left = crate::provider::MAX_DECODED;
    let err = scan(
        &mut root,
        FeedName::new("test").unwrap(),
        empty_dag(24).as_slice(),
        &mut left,
        &CancellationToken::new(),
        |_, _, _, _, _| panic!("preflight must reject before output"),
    )
    .unwrap_err();
    assert_eq!(
        crate::extract::input_failure(&err),
        Some("provider MMDB traversal limit")
    );
    fixture.assert_clean();
}
