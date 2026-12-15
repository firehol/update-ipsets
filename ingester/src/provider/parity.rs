//! Opt-in IPv4 mapping comparisons against the production Go provider APIs.
//! Rust imports packaged bodies. Go's MMDB API requires their raw companion.
use super::{
    import_files, mmdb, open,
    tests::{pax_record, source, tar_fixture, zip_fixture, Fixture},
    Error, Family, Label, Metadata, Outcome,
};
use crate::layout::Root;
use iprange_livedb::{FeedName, ImmutableReader, RangeSource};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    env,
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

#[derive(Debug, Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase")]
struct Mapping {
    digest: String,
    length: u64,
    failed: bool,
}

fn role(format: &str) -> &'static str {
    match format {
        "caida_prefix2as"
        | "iptoasn_combined_tsv"
        | "dbip_asn_lite_mmdb"
        | "maxmind_asn_mmdb_tar_gz" => "asn",
        "ipdeny_country_tar_gz"
        | "ipip_country_zip"
        | "maxmind_country_csv"
        | "ip2location_country_zip"
        | "dbip_country_csv" => "geoip",
        _ => panic!("unknown provider format"),
    }
}

fn reference(format: &str, path: &Path) -> Mapping {
    let executable = env::var_os("INGESTER_PROCESSOR_ORACLE").expect("build tests/reference first");
    let mut child = Command::new(executable)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    serde_json::to_writer(
        child.stdin.take().unwrap(),
        &serde_json::json!({
            "ProviderRole": role(format),
            "ProviderFormat": format,
            "InputPath": path,
        }),
    )
    .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    serde_json::from_slice(&output.stdout).unwrap()
}

// Hash the same inclusive runs as tests/reference/provider.go. Length-prefix
// variable strings so neither punctuation nor embedded NUL can alias a record.
#[derive(Default)]
struct Runs {
    hash: Sha256,
    count: u64,
}
impl Runs {
    fn emit(&mut self, from: u32, to: u32, asn: u32, label: &str) {
        for value in [from, to, asn, u32::try_from(label.len()).unwrap()] {
            self.hash.update(value.to_le_bytes());
        }
        self.hash.update(label.as_bytes());
        self.count += 1;
    }

    fn finish(self) -> Mapping {
        Mapping {
            digest: crate::hash::hex(&self.hash.finalize()),
            length: self.count,
            failed: false,
        }
    }
}

fn published(reader: &ImmutableReader) -> Mapping {
    let metadata: Metadata =
        serde_json::from_slice(&reader.metadata_json().unwrap().unwrap()).unwrap();
    let mut runs = Runs::default();
    if metadata.manifest.kind == "geoip" {
        for (index, label) in metadata.labels.iter().enumerate() {
            let Label::Country(code) = label else {
                panic!("expected country")
            };
            let mut source = reader
                .named_feed_source_v4(&format!("label{index}"))
                .unwrap();
            while let Some(batch) = source.next_batch().unwrap() {
                for range in batch {
                    runs.emit(range.from.0, range.to.0, 0, code);
                }
            }
        }
    } else {
        let mut source = reader.direct_range_source_v4().unwrap();
        while let Some(batch) = source.next_batch().unwrap() {
            for range in batch {
                let Label::Asn(asn, name) = &metadata.labels[range.value as usize] else {
                    panic!("expected ASN")
                };
                // A nameless AS0 has the same Go lookup value as an unmapped gap.
                if *asn != 0 || !name.is_empty() {
                    runs.emit(range.from.0, range.to.0, *asn, name);
                }
            }
        }
    }
    runs.finish()
}

fn imported(format: &str, body: &Path) -> Result<Mapping, Error> {
    let root_dir = Fixture::new();
    let mut root = Root::open(&root_dir.0).unwrap();
    let name = FeedName::new("reference").unwrap();
    let source = source(format, role(format), Family::Ipv4);
    let outcome = import_files(&mut root, name, &source, &[body.to_owned()])?;
    assert!(matches!(outcome, Outcome::Applied(_)));
    let reader = open(&root, name).unwrap().unwrap().ipv4.unwrap();
    Ok(published(&reader))
}

fn compare(format: &str, body: &Path, go_input: &Path) {
    let expected = reference(format, go_input);
    assert!(
        !expected.failed && expected.length > 0,
        "{format}: Go failed or empty"
    );
    let actual = imported(format, body).unwrap();
    assert_eq!(actual, expected, "{format}: IPv4 mappings differ");
    eprintln!("{format}: {} matching IPv4 ranges", actual.length);
}

#[test]
#[ignore = "requires INGESTER_PROCESSOR_ORACLE and local provider body"]
fn downloaded_body() {
    let format = env::var("INGESTER_PROVIDER_FORMAT").unwrap();
    let body = PathBuf::from(env::var_os("INGESTER_PROVIDER_BODY").unwrap());
    let raw = match format.as_str() {
        "dbip_asn_lite_mmdb" | "maxmind_asn_mmdb_tar_gz" => {
            PathBuf::from(env::var_os("INGESTER_PROVIDER_MMDB").expect("supply extracted raw MMDB"))
        }
        _ => body.clone(),
    };
    compare(&format, &body, &raw);
}

#[test]
#[ignore = "requires INGESTER_PROCESSOR_ORACLE"]
fn nine_provider_formats() {
    let f = Fixture::new();
    for (format, text) in [
        ("iptoasn_combined_tsv", concat!(
            "192.0.2.4\t192.0.2.8\t64512\tZZ\tOther\n",
            "192.0.2.0\t192.0.2.3\t64512\tZZ\t Example Org \n",
            "192.0.2.7\t192.0.2.10\t64513\tZZ\tNext\n",
            "192.0.2.11\t192.0.2.15\t0\tZZ\tUnrouted\n",
            "2001:db8::\t2001:db8::f\t64514\tZZ\tIPv6\n",
        )),
        ("caida_prefix2as", "192.0.2.0 26 64512_64513\n192.0.2.64 26 64512\n192.0.2.128 26 64513,64514\n192.0.2.192 26 0\n"),
        ("dbip_country_csv", "0.0.0.0,0.0.0.0,ZZ\n192.0.2.0,192.0.2.8,us\n192.0.2.4,192.0.2.10,CA\ninvalid,row,ignored\n2001:db8::,2001:db8::f,DE\n"),
    ] {
        let path = f.gzip(format, text);
        compare(format, &path, &path);
    }

    let path = f.0.join("zones.tar.gz");
    let pax = pax_record("path", "nested/us.zone") + &pax_record("size", "13");
    tar_fixture(
        &path,
        &[
            (b'0', "us.zone", b"198.51.100.0/24\n", None),
            (b'x', "pax", pax.as_bytes(), None),
            (b'0', "ignored", b"192.0.2.0/24\n", Some(1)),
            (
                b'0',
                "ca.zone",
                b"192.0.2.128/25\n010.0.0.0/8\n0b1010.0.0.1/32\n0o14.0.0.1/32\n1_3.0.0.1/32\n198.51.100.0 / 24\n203.0.113.1/4294967295\n",
                None,
            ),
        ],
    );
    compare("ipdeny_country_tar_gz", &path, &path);

    let path = f.0.join("country.zip");
    zip_fixture(
        &path,
        &[
            (
                "country.txt",
                "192.0.2.0/24 us\n192.0.2.8-192.0.2.15 ca\n192.0.2.16 -\n",
            ),
            ("country.txt", "192.0.2.0/24 ca\n"),
        ],
    );
    compare("ipip_country_zip", &path, &path);
    zip_fixture(
        &path,
        &[(
            "nested/IP2LOCATION-LITE-DB1.CSV",
            "0,0,-,Unknown\n3221225984,3221226239,US,Example\n4294967295,4294967295,CA,Canada\n",
        )],
    );
    compare("ip2location_country_zip", &path, &path);
    zip_fixture(&path, &[
        ("dir/GeoLite2-Country-Blocks-IPv4.csv", "network,id,registered,represented,anonymous,satellite\n192.0.2.0/24,1,2,3,1,0\n192.0.2.128/25,1,,,0,1\n"),
        ("dir/GeoLite2-Country-Locations-en.csv", "id,locale,continent,continent_name,country,country_name\n1,en,NA,America,US,USA\n1,en,NA,America,CA,Canada\n2,en,EU,Europe,DE,Germany\n3,en,EU,Europe,FR,France\n"),
    ]);
    compare("maxmind_country_csv", &path, &path);

    let data = mmdb::fixture(false);
    let raw = f.0.join("raw.mmdb");
    fs::write(&raw, &data).unwrap();
    let package = f.0.join("dbip.gz");
    let mut gz = flate2::write::GzEncoder::new(
        File::create(&package).unwrap(),
        flate2::Compression::default(),
    );
    gz.write_all(&data).unwrap();
    gz.finish().unwrap();
    compare("dbip_asn_lite_mmdb", &package, &raw);
    let package = f.0.join("asn.tar.gz");
    tar_fixture(&package, &[(b'0', "dir/database.mmdb", &data, None)]);
    compare("maxmind_asn_mmdb_tar_gz", &package, &raw);
}

#[test]
#[ignore = "requires INGESTER_PROCESSOR_ORACLE"]
fn caida_nested_prefix_is_an_intentional_difference() {
    let f = Fixture::new();
    let path = f.gzip(
        "nested.gz",
        "192.0.2.0 24 64512\n192.0.2.64 26 64513\n192.0.2.64 26 64514\n",
    );
    let mut legacy = Runs::default();
    legacy.emit(0xc0000200, 0xc00002ff, 64512, "");
    assert_eq!(reference("caida_prefix2as", &path), legacy.finish());
    let mut longest = Runs::default();
    longest.emit(0xc0000200, 0xc000023f, 64512, "");
    longest.emit(0xc0000240, 0xc000027f, 64513, "");
    longest.emit(0xc0000280, 0xc00002ff, 64512, "");
    assert_eq!(
        imported("caida_prefix2as", &path).unwrap(),
        longest.finish()
    );
}

#[test]
#[ignore = "requires INGESTER_PROCESSOR_ORACLE"]
fn malformed_inputs_are_rejected() {
    let f = Fixture::new();
    for (format, text) in [
        ("caida_prefix2as", "192.0.2.0 33 64512\n"),
        (
            "iptoasn_combined_tsv",
            "192.0.2.9\t192.0.2.0\t64512\tUS\tExample\n",
        ),
        ("dbip_country_csv", "192.0.2.0,192.0.2.1,\"unterminated\n"),
    ] {
        let path = f.gzip(format, text);
        assert!(reference(format, &path).failed, "{format}");
        assert!(
            matches!(imported(format, &path), Err(Error::Rejected(_))),
            "{format}"
        );
    }
}

// Go uses an unstable sort for identical endpoints, so the first-in-input
// contract is checked independently of whichever order that sort returns.
#[test]
fn iptoasn_equal_endpoints_keep_the_first_input() {
    let f = Fixture::new();
    let path = f.gzip(
        "ties.gz",
        "192.0.2.0\t192.0.2.255\t64513\tZZ\tFirst\n192.0.2.0\t192.0.2.255\t64512\tZZ\tSecond\n",
    );
    let mut expected = Runs::default();
    expected.emit(0xc0000200, 0xc00002ff, 64513, "First");
    assert_eq!(
        imported("iptoasn_combined_tsv", &path).unwrap(),
        expected.finish()
    );
}

#[test]
#[ignore = "requires INGESTER_PROCESSOR_ORACLE"]
fn ipdeny_extended_headers() {
    let f = Fixture::new();
    let path = f.0.join("zones.tar.gz");
    let format = "ipdeny_country_tar_gz";
    let pax = pax_record("path", "us.zone")
        + &pax_record("mtime", "-1.0000123")
        + &pax_record("uid", "invalid")
        + &pax_record("uid", "123");
    tar_fixture(
        &path,
        &[
            (b'x', "pax", pax.as_bytes(), None),
            (b'L', "longname", b"\0", None),
            (b'0', "ignored", b"192.0.2.0/25\n", None),
            (b'x', "pax", pax.as_bytes(), None),
            (b'L', "longname", b"nested/ca.zone\0", None),
            (b'0', "ignored", b"192.0.2.128/25\n", None),
        ],
    );
    compare(format, &path, &path);
    for (field, invalid) in [("mtime", "1.2x"), ("gid", "NaN"), ("size", "-1")] {
        let pax = pax_record(field, invalid);
        tar_fixture(
            &path,
            &[
                (b'x', "pax", pax.as_bytes(), None),
                (b'0', "us.zone", b"192.0.2.0/24\n", None),
            ],
        );
        assert!(reference(format, &path).failed, "{field}");
        assert!(
            matches!(imported(format, &path), Err(Error::Rejected(_))),
            "{field}"
        );
    }
}
