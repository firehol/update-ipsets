use super::*;
use crate::{catalog::Source, layout::Root};
use iprange_livedb::{FeedName, Ipv4Key, Ipv6Key};
use std::{
    fs::{self, File},
    io::Write,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};
pub(super) struct Fixture(pub(super) PathBuf);
impl Fixture {
    pub(super) fn new() -> Self {
        static ID: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "provider-{}-{}",
            std::process::id(),
            ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    pub(super) fn gzip(&self, name: &str, body: &str) -> PathBuf {
        let path = self.0.join(name);
        let mut gz = flate2::write::GzEncoder::new(
            File::create(&path).unwrap(),
            flate2::Compression::default(),
        );
        gz.write_all(body.as_bytes()).unwrap();
        gz.finish().unwrap();
        path
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
pub(super) fn source(format: &str, role: &str, family: Family) -> Source {
    Source {
        roles: vec![role.into()],
        provider_inputs: vec![Input {
            family,
            url: "https://example.invalid/provider".into(),
            format: format.into(),
        }],
        ..Source::default()
    }
}
#[test]
fn dual_family_import_preserves_tuple_dictionary_and_never_enters_threat_state() {
    let f = Fixture::new();
    let mut root = Root::open(&f.0).unwrap();
    let name = FeedName::new("test").unwrap();
    let body = f.gzip(
        "input.gz",
        "1.0.0.0\t1.0.0.9\t64512\tZZ\tExample\n2001:db8::\t2001:db8::f\t64513\tZZ\tOther\n",
    );
    assert!(matches!(
        import_files(
            &mut root,
            name,
            &source("iptoasn_combined_tsv", "asn", Family::Both),
            &[body]
        )
        .unwrap(),
        Outcome::Applied(_)
    ));
    let r = open(&root, name).unwrap().unwrap();
    let v4 = r.ipv4.unwrap();
    let v6 = r.ipv6.unwrap();
    let metadata: Metadata = serde_json::from_slice(&v4.metadata_json().unwrap().unwrap()).unwrap();
    let id = v4.lookup_direct_v4(Ipv4Key(0x01000001)).unwrap().unwrap();
    assert_eq!(
        metadata.labels[id as usize],
        Label::Asn(64512, "Example".into())
    );
    let id = v6
        .lookup_direct_v6(Ipv6Key::from_u128(
            "2001:db8::1".parse::<std::net::Ipv6Addr>().unwrap().into(),
        ))
        .unwrap()
        .unwrap();
    assert_eq!(
        metadata.labels[id as usize],
        Label::Asn(64513, "Other".into())
    );
    assert!(!f.0.join("data/feeds").exists());
    assert!(!f.0.join("data/providers/test/apply/intent.json").exists());
    recover(&mut root).unwrap();
    recover(&mut root).unwrap();
}
#[test]
fn caida_longest_prefix_and_first_equal_prefix_win() {
    let f = Fixture::new();
    let mut root = Root::open(&f.0).unwrap();
    let name = FeedName::new("test").unwrap();
    let body = f.gzip(
        "input.gz",
        "10.1.0.0\t16\t64512\n10.0.0.0\t8\t64513\n10.1.0.0\t16\t64514\n",
    );
    import_files(
        &mut root,
        name,
        &source("caida_prefix2as", "asn", Family::Ipv4),
        &[body],
    )
    .unwrap();
    let r = open(&root, name).unwrap().unwrap().ipv4.unwrap();
    let metadata: Metadata = serde_json::from_slice(&r.metadata_json().unwrap().unwrap()).unwrap();
    for (ip, asn) in [(0x0a010001, 64512), (0x0a020001, 64513)] {
        let id = r.lookup_direct_v4(Ipv4Key(ip)).unwrap().unwrap();
        assert_eq!(metadata.labels[id as usize], Label::Asn(asn, "".into()));
    }
}
#[test]
fn malformed_provider_is_quarantined_and_recovery_is_repeatable() {
    let f = Fixture::new();
    let mut root = Root::open(&f.0).unwrap();
    let name = FeedName::new("test").unwrap();
    let body = f.gzip("input.gz", "1.0.0.9\t1.0.0.0\t64512\tZZ\tExample\n");
    let error = import_files(
        &mut root,
        name,
        &source("iptoasn_combined_tsv", "asn", Family::Both),
        &[body],
    )
    .unwrap_err();
    assert!(matches!(error, Error::Rejected(_)), "{error:?}");
    assert!(current(&root, name).unwrap().is_none());
    assert_eq!(
        fs::read_dir(f.0.join("data/providers/test/quarantine"))
            .unwrap()
            .count(),
        1
    );
    recover(&mut root).unwrap();
    recover(&mut root).unwrap();
    assert!(!f.0.join("data/providers/test/apply/intent.json").exists());
}
pub(super) fn zip_fixture(path: &std::path::Path, members: &[(&str, &str)]) {
    // Hand-built stored ZIP allows duplicate names rejected by the writer API.
    fn crc(bytes: &[u8]) -> u32 {
        let mut c = !0u32;
        for &b in bytes {
            c ^= u32::from(b);
            for _ in 0..8 {
                c = (c >> 1) ^ (0xedb88320u32.wrapping_mul(c & 1));
            }
        }
        !c
    }
    let mut bytes = Vec::new();
    let mut central = Vec::new();
    for (name, body) in members {
        let name = name.as_bytes();
        let body = body.as_bytes();
        let offset = bytes.len() as u32;
        let checksum = crc(body);
        bytes.extend(b"PK\x03\x04");
        bytes.extend([20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        bytes.extend(checksum.to_le_bytes());
        bytes.extend((body.len() as u32).to_le_bytes());
        bytes.extend((body.len() as u32).to_le_bytes());
        bytes.extend((name.len() as u16).to_le_bytes());
        bytes.extend([0, 0]);
        bytes.extend(name);
        bytes.extend(body);
        central.extend(b"PK\x01\x02");
        central.extend([20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        central.extend(checksum.to_le_bytes());
        central.extend((body.len() as u32).to_le_bytes());
        central.extend((body.len() as u32).to_le_bytes());
        central.extend((name.len() as u16).to_le_bytes());
        central.extend([0u8; 12]);
        central.extend(offset.to_le_bytes());
        central.extend(name);
    }
    let start = bytes.len() as u32;
    let size = central.len() as u32;
    bytes.extend(central);
    bytes.extend(b"PK\x05\x06\0\0\0\0");
    bytes.extend((members.len() as u16).to_le_bytes());
    bytes.extend((members.len() as u16).to_le_bytes());
    bytes.extend(size.to_le_bytes());
    bytes.extend(start.to_le_bytes());
    bytes.extend([0, 0]);
    fs::write(path, bytes).unwrap();
}
#[test]
fn zip_duplicate_country_members_use_first_and_keep_original_labels() {
    let f = Fixture::new();
    let mut root = Root::open(&f.0).unwrap();
    let name = FeedName::new("test").unwrap();
    let path = f.0.join("input.zip");
    zip_fixture(
        &path,
        &[
            ("country.txt", "1.0.0.0/24 us\n"),
            ("country.txt", "1.0.0.0/24 ca\n"),
        ],
    );
    import_files(
        &mut root,
        name,
        &source("ipip_country_zip", "geoip", Family::Ipv4),
        &[path],
    )
    .unwrap();
    let r = open(&root, name).unwrap().unwrap().ipv4.unwrap();
    let metadata: Metadata = serde_json::from_slice(&r.metadata_json().unwrap().unwrap()).unwrap();
    assert_eq!(metadata.labels, vec![Label::Country("US".into())]);
    assert!(r
        .lookup_membership_v4(Ipv4Key(0x01000001))
        .unwrap()
        .is_some());
}
#[test]
fn geolite_multi_label_and_family_separation() {
    let f = Fixture::new();
    let mut root = Root::open(&f.0).unwrap();
    let name = FeedName::new("test").unwrap();
    let path = f.0.join("input.zip");
    zip_fixture(&path,&[("GeoLite2-Country-Locations-en.csv","id,locale,continent,continent_name,country,country_name\n1,en,NA,America,US,United States\n2,en,NA,America,CA,Canada\n"),("GeoLite2-Country-Blocks-IPv4.csv","network,id,registered,represented,anonymous,satellite\n1.0.0.0/24,1,2,,1,0\n"),("GeoLite2-Country-Blocks-IPv6.csv","network,id,registered,represented,anonymous,satellite\n2001:db8::/120,2,,,0,1\n")]);
    import_files(
        &mut root,
        name,
        &source("maxmind_country_csv", "geoip", Family::Both),
        &[path],
    )
    .unwrap();
    let mut c = crate::catalog::Catalog::default();
    c.sources
        .insert(name, source("maxmind_country_csv", "geoip", Family::Both));
    let merged = FeedName::new("merged").unwrap();
    c.merges.insert(
        merged,
        serde_saphyr::from_str("sources: [anonymous]").unwrap(),
    );
    crate::store::refresh_merges(&mut root, &c, u32::MAX.into(), &Default::default()).unwrap();
    assert_eq!(
        crate::store::state(&root, merged)
            .unwrap()
            .unwrap()
            .addresses,
        256
    );
    let r = open(&root, name).unwrap().unwrap();
    let v4 = r.ipv4.unwrap();
    let v6 = r.ipv6.unwrap();
    let metadata: Metadata = serde_json::from_slice(&v4.metadata_json().unwrap().unwrap()).unwrap();
    assert_eq!(
        metadata.labels,
        vec![
            Label::Country("ANONYMOUS".into()),
            Label::Country("CA".into()),
            Label::Country("SATELLITE".into()),
            Label::Country("US".into())
        ]
    );
    let mut cursor = v4.feed_cursor().unwrap();
    let mut indices = std::collections::BTreeMap::new();
    while let Some(feed) = cursor.next_feed().unwrap() {
        indices.insert(feed.name.as_str().to_owned(), feed.index);
    }
    let m = v4
        .lookup_membership_v4(Ipv4Key(0x01000001))
        .unwrap()
        .unwrap();
    for label in [0, 1, 3] {
        assert!(m.contains_index(indices[&format!("label{label}")]).unwrap())
    }
    assert!(!m.contains_index(indices["label2"]).unwrap());
    assert!(v6
        .lookup_membership_v6(Ipv6Key::from_u128(
            "2001:db8::1".parse::<std::net::Ipv6Addr>().unwrap().into()
        ))
        .unwrap()
        .is_some());
}
pub(super) fn tar_fixture(path: &std::path::Path, entries: &[(u8, &str, &[u8], Option<u64>)]) {
    let mut gz =
        flate2::write::GzEncoder::new(File::create(path).unwrap(), flate2::Compression::default());
    for (kind, name, body, size) in entries {
        let mut header = tar::Header::new_ustar();
        header.set_path(name).unwrap();
        header.set_entry_type(tar::EntryType::new(*kind));
        header.set_size(size.unwrap_or(body.len() as u64));
        header.set_mode(0o600);
        header.set_cksum();
        gz.write_all(header.as_bytes()).unwrap();
        gz.write_all(body).unwrap();
        gz.write_all(&vec![0; (512 - body.len() % 512) % 512])
            .unwrap();
    }
    gz.write_all(&[0; 1024]).unwrap();
    gz.finish().unwrap();
}
pub(super) fn pax_record(key: &str, value: &str) -> String {
    let mut length = key.len() + value.len() + 3;
    loop {
        let actual = format!("{length} {key}={value}\n");
        if actual.len() == length {
            return actual;
        }
        length = actual.len();
    }
}
#[test]
fn tar_pax_size_and_duplicate_country_replacement() {
    let f = Fixture::new();
    let mut root = Root::open(&f.0).unwrap();
    let name = FeedName::new("test").unwrap();
    let path = f.0.join("input.tar.gz");
    let pax = pax_record("path", "nested/us.zone") + &pax_record("size", "11");
    tar_fixture(
        &path,
        &[
            (b'0', "us.zone", b"1.0.0.0/24\n", None),
            (b'x', "pax", pax.as_bytes(), None),
            (b'0', "ignored", b"2.0.0.0/24\n", Some(1)),
        ],
    );
    import_files(
        &mut root,
        name,
        &source("ipdeny_country_tar_gz", "geoip", Family::Ipv4),
        &[path],
    )
    .unwrap();
    let r = open(&root, name).unwrap().unwrap().ipv4.unwrap();
    assert!(r
        .lookup_membership_v4(Ipv4Key(0x01000001))
        .unwrap()
        .is_none());
    assert!(r
        .lookup_membership_v4(Ipv4Key(0x02000001))
        .unwrap()
        .is_some());
}
#[test]
fn sparse_tar_is_explicitly_rejected() {
    for kind in *b"Sx" {
        let f = Fixture::new();
        let mut root = Root::open(&f.0).unwrap();
        let name = FeedName::new("test").unwrap();
        let path = f.0.join("input.tar.gz");
        let pax = pax_record("GNU.sparse.major", "1");
        tar_fixture(&path, &[(kind, "us.zone", pax.as_bytes(), None)]);
        let error = import_files(
            &mut root,
            name,
            &source("ipdeny_country_tar_gz", "geoip", Family::Ipv4),
            &[path],
        )
        .unwrap_err();
        assert!(matches!(error, Error::Rejected(_)), "{error:?}");
        assert!(error.to_string().contains("sparse TAR is unsupported"));
        recover(&mut root).unwrap();
    }
}
#[test]
fn truncated_gzip_is_rejected_not_an_operational_failure() {
    let f = Fixture::new();
    let mut root = Root::open(&f.0).unwrap();
    let name = FeedName::new("test").unwrap();
    let path = f.0.join("input.gz");
    fs::write(&path, b"\x1f\x8b\x08").unwrap();
    let error = import_files(
        &mut root,
        name,
        &source("dbip_country_csv", "geoip", Family::Both),
        &[path],
    )
    .unwrap_err();
    assert!(matches!(error, Error::Rejected(_)), "{error:?}");
    recover(&mut root).unwrap();
}
fn stage_body(root: &Root, name: FeedName, body: PathBuf) {
    let dir = root
        .path()
        .join("spool/provider-inputs")
        .join(name.as_str());
    crate::store::files::remove(&dir.join("settled.json")).unwrap();
    let paths = acquisition::components(root, name, 1);
    fs::create_dir_all(paths[0].parent().unwrap()).unwrap();
    fs::copy(body, &paths[0]).unwrap();
    let receipt = crate::fetch::Receipt {
        hash: publish::hash_file(&paths[0]).unwrap(),
        stamp: 100,
        fetched_at: 100,
        last_modified: None,
    };
    crate::store::files::json(&paths[0].with_file_name("receipt.json"), &receipt).unwrap();
}
fn staged(f: &Fixture, text: &str) -> (Root, FeedName, Vec<Input>, Vec<PathBuf>) {
    let root = Root::open(&f.0).unwrap();
    let name = FeedName::new("test").unwrap();
    let paths = acquisition::components(&root, name, 1);
    fs::create_dir_all(paths[0].parent().unwrap()).unwrap();
    let body = f.gzip("staged.gz", text);
    stage_body(&root, name, body);
    let inputs = source("iptoasn_combined_tsv", "asn", Family::Both).provider_inputs;
    crate::store::files::json(
        &f.0.join("spool/provider-inputs/test/acquisition.json"),
        &serde_json::json!({"schema":1,"kind":"asn","inputs":inputs,"attributes":{}}),
    )
    .unwrap();
    (root, name, inputs, paths)
}
#[test]
fn rejected_refresh_preserves_previous_generation() {
    let f = Fixture::new();
    let (mut root, name, inputs, paths) = staged(&f, "1.0.0.0\t1.0.0.9\t64512\tZZ\tOriginal\n");
    let old = publish::publish(&mut root, name, "asn", inputs.clone(), &paths, 100).unwrap();
    recovery::finish(&root, name).unwrap();
    let bad = f.gzip("bad.gz", "1.0.0.9\t1.0.0.0\t64513\tZZ\tBroken\n");
    stage_body(&root, name, bad);
    let err = publish::publish(&mut root, name, "asn", inputs, &paths, 101).unwrap_err();
    assert!(crate::extract::input_failure(&err).is_some());
    assert_eq!(current(&root, name).unwrap(), Some(old));
    recover(&mut root).unwrap();
    recover(&mut root).unwrap();
}
#[test]
#[ignore = "subprocess helper"]
fn publication_child() {
    let path = PathBuf::from(std::env::var_os("PROVIDER_TEST_ROOT").unwrap());
    let mut root = Root::open(&path).unwrap();
    let name = FeedName::new("test").unwrap();
    let paths = acquisition::components(&root, name, 1);
    publish::publish(
        &mut root,
        name,
        "asn",
        source("iptoasn_combined_tsv", "asn", Family::Both).provider_inputs,
        &paths,
        101,
    )
    .unwrap();
    recovery::finish(&root, name).unwrap();
}
#[test]
fn provider_crash_replay_publishes_whole_generation() {
    for point in [
        "intent",
        "decoded",
        "ipv4.v4",
        "ipv6.v4",
        "raw",
        "generation",
        "retiring",
        "manifest",
        "cleanup",
    ] {
        let f = Fixture::new();
        let (mut root, name, inputs, paths) = staged(&f, "1.0.0.0\t1.0.0.9\t64512\tZZ\tOriginal\n");
        let old = publish::publish(&mut root, name, "asn", inputs, &paths, 100).unwrap();
        recovery::finish(&root, name).unwrap();
        let body = f.gzip(
            "changed.gz",
            "2.0.0.0\t2.0.0.9\t64513\tZZ\tNew\n2001:db8::\t2001:db8::f\t64513\tZZ\tNew\n",
        );
        stage_body(&root, name, body);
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
        let observed = current(&root, name).unwrap().unwrap();
        if !matches!(point, "manifest" | "cleanup" | "retiring") {
            assert_eq!(observed, old, "{point}")
        }
        recover(&mut root).unwrap();
        recover(&mut root).unwrap();
        let reader = open(&root, name).unwrap().unwrap();
        assert_eq!(reader.manifest.stamp, 101, "{point}");
        bundle::verify(&root, name, &reader.manifest).unwrap();
        assert_eq!(
            fs::read_dir(f.0.join("data/providers/test/generations"))
                .unwrap()
                .count(),
            1,
            "{point}"
        );
        assert!(reader
            .ipv4
            .unwrap()
            .lookup_direct_v4(Ipv4Key(0x02000001))
            .unwrap()
            .is_some());
        assert!(reader
            .ipv6
            .unwrap()
            .lookup_direct_v6(Ipv6Key::from_u128(
                "2001:db8::1".parse::<std::net::Ipv6Addr>().unwrap().into()
            ))
            .unwrap()
            .is_some());
    }
}
#[test]
fn mmdb_and_tar_mmdb_imports_support_ipv6() {
    for format in ["dbip_asn_lite_mmdb", "maxmind_asn_mmdb_tar_gz"] {
        let f = Fixture::new();
        let mut root = Root::open(&f.0).unwrap();
        let name = FeedName::new("test").unwrap();
        let path = f.0.join("input.gz");
        let data = mmdb::fixture(true);
        if format == "dbip_asn_lite_mmdb" {
            let mut gz = flate2::write::GzEncoder::new(
                File::create(&path).unwrap(),
                flate2::Compression::default(),
            );
            gz.write_all(&data).unwrap();
            gz.finish().unwrap();
        } else {
            tar_fixture(&path, &[(b'0', "dir/database.mmdb", &data, None)]);
        }
        import_files(
            &mut root,
            name,
            &source(format, "asn", Family::Both),
            &[path],
        )
        .unwrap();
        let r = open(&root, name).unwrap().unwrap();
        let v6 = r.ipv6.unwrap();
        assert!(v6
            .lookup_direct_v6(Ipv6Key::from_u128(1 << 127))
            .unwrap()
            .is_some());
        assert!(r.ipv4.is_some());
    }
}
#[test]
fn numeric_ipv6_country_and_csv_dual_family_imports() {
    for (format, family) in [
        ("ip2location_country_zip", Family::Ipv6),
        ("dbip_country_csv", Family::Both),
    ] {
        let f = Fixture::new();
        let mut root = Root::open(&f.0).unwrap();
        let name = FeedName::new("test").unwrap();
        let path = if format == "ip2location_country_zip" {
            let path = f.0.join("input.zip");
            zip_fixture(&path,&[("IP2LOCATION-LITE-DB1.IPV6.CSV","\"42540766411282592856903984951653826560\",\"42540766411282592856903984951653826575\",\"US\",\"United States\"\n")]);
            path
        } else {
            f.gzip(
                "input.gz",
                "1.0.0.0,1.0.0.9,US\n2001:db8::,2001:db8::f,CA\n",
            )
        };
        import_files(&mut root, name, &source(format, "geoip", family), &[path]).unwrap();
        let r = open(&root, name).unwrap().unwrap();
        assert!(r
            .ipv6
            .unwrap()
            .lookup_membership_v6(Ipv6Key::from_u128(
                "2001:db8::1".parse::<std::net::Ipv6Addr>().unwrap().into()
            ))
            .unwrap()
            .is_some());
        assert_eq!(r.ipv4.is_some(), family == Family::Both);
    }
}
#[test]
fn provider_mapping_cannot_enter_ordinary_feed_application() {
    assert!(crate::store::validate_source(&Source {
        ipv: Some("ipv4".into()),
        ..source("iptoasn_combined_tsv", "asn", Family::Both)
    })
    .is_err());
}
#[test]
fn stale_intent_cannot_roll_back_a_newer_generation() {
    let f = Fixture::new();
    let (mut root, name, inputs, paths) = staged(&f, "1.0.0.0\t1.0.0.9\t64512\tZZ\tOriginal\n");
    let old = publish::publish(&mut root, name, "asn", inputs.clone(), &paths, 100).unwrap();
    recovery::finish(&root, name).unwrap();
    let body = f.gzip("changed.gz", "2.0.0.0\t2.0.0.9\t64513\tZZ\tNew\n");
    stage_body(&root, name, body);
    let new = publish::publish(&mut root, name, "asn", inputs, &paths, 101).unwrap();
    recovery::finish(&root, name).unwrap();
    crate::store::files::json(
        &f.0.join("data/providers/test/apply/intent.json"),
        &publish::Intent {
            manifest: old,
            previous: None,
        },
    )
    .unwrap();
    assert!(recover(&mut root).is_err());
    assert_eq!(current(&root, name).unwrap(), Some(new));
}
#[test]
fn missing_credentials_record_failed_attempt_and_preserve_generation() {
    let f = Fixture::new();
    let (mut root, name, inputs, paths) = staged(&f, "1.0.0.0\t1.0.0.9\t64512\tZZ\tOriginal\n");
    let old = publish::publish(&mut root, name, "asn", inputs, &paths, 100).unwrap();
    recovery::finish(&root, name).unwrap();
    let mut source = source("iptoasn_combined_tsv", "asn", Family::Both);
    source.provider_inputs[0].url =
        "https://example.invalid/${PROVIDER_TEST_UNSET_CREDENTIAL_183917}".into();
    assert!(matches!(
        ingest(&mut root, name, &source),
        Err(Error::Acquisition(
            crate::acquire::Error::MissingEnvironment
        ))
    ));
    assert_eq!(current(&root, name).unwrap(), Some(old));
    let status: serde_json::Value =
        crate::store::files::read_json(&f.0.join("data/providers/test/attempt.json")).unwrap();
    assert_eq!(status["status"], "unavailable");
}
#[test]
fn completed_component_acquisition_replays_without_catalog_or_network() {
    let f = Fixture::new();
    let mut root = Root::open(&f.0).unwrap();
    let name = FeedName::new("test").unwrap();
    let source = source("iptoasn_combined_tsv", "asn", Family::Both);
    let dir = f.0.join("spool/provider-inputs/test");
    fs::create_dir_all(&dir).unwrap();
    crate::store::files::json(&dir.join("acquisition.json"),&serde_json::json!({"schema":1,"kind":"asn","inputs":source.provider_inputs,"attributes":{}})).unwrap();
    let part = dir.join("component0");
    fs::create_dir(&part).unwrap();
    let component = Root::open(&part).unwrap();
    let body = f.gzip("input.gz", "1.0.0.0\t1.0.0.9\t64512\tZZ\tOriginal\n");
    crate::fetch::Fetcher::for_source(&Source::default())
        .unwrap()
        .accept_component(
            &component,
            FeedName::new("body").unwrap(),
            File::open(body).unwrap(),
            None,
        )
        .unwrap();
    drop(component);
    recover(&mut root).unwrap();
    recover(&mut root).unwrap();
    assert!(open(&root, name)
        .unwrap()
        .unwrap()
        .ipv4
        .unwrap()
        .lookup_direct_v4(Ipv4Key(0x01000001))
        .unwrap()
        .is_some());
}

#[path = "recovery_cases.rs"]
mod recovery_cases;
