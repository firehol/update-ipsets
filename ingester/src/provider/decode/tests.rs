use super::*;
use crate::{
    extract::input_failure,
    provider::tests::{pax_record, source, tar_fixture, zip_fixture, Fixture},
};
use std::fs;

fn member(output: &mut Vec<u8>, kind: u8, name: &[u8], data: &[u8], edit: impl FnOnce(&mut [u8])) {
    let mut h = tar::Header::new_ustar();
    h.set_entry_type(tar::EntryType::new(kind));
    h.set_size(data.len() as u64);
    h.as_mut_bytes()[..name.len()].copy_from_slice(name);
    edit(h.as_mut_bytes());
    h.set_cksum();
    output.extend(h.as_bytes());
    output.extend(data);
    output.resize(output.len().next_multiple_of(512), 0);
}

fn walk(data: &[u8]) -> io::Result<Vec<Vec<u8>>> {
    let mut names = Vec::new();
    let budget = Decoded::new();
    let input = budget.reader(data, &CancellationToken::new());
    tar_entries::walk(input, &budget, |path, regular, _| {
        if regular {
            names.push(path.to_vec());
        }
        Ok(())
    })?;
    Ok(names)
}

#[test]
fn tar_validates_numeric_fields_even_on_skipped_members() {
    for index in [100, 108, 116, 124, 136, 329, 337] {
        let mut bytes = Vec::new();
        member(&mut bytes, b'0', b"skip", b"", |h| h[index] = b'8');
        assert!(
            input_failure(&walk(&bytes).unwrap_err()).is_some(),
            "{index}"
        );
    }
    let mut bytes = Vec::new();
    member(&mut bytes, b'0', b"raw\xff.zone", b"!", |h| {
        h[124..136].fill(0);
        h[124] = 0x80;
        h[135] = 1;
        h[136..148].fill(0xff);
        h[345..348].copy_from_slice(b"dir");
    });
    assert_eq!(walk(&bytes).unwrap(), [b"dir/raw\xff.zone".to_vec()]);
    member(&mut bytes, b'0', b"overflow", b"", |h| {
        h[136..148].fill(0x81)
    });
    assert!(input_failure(&walk(&bytes).unwrap_err()).is_some());
}

#[test]
fn tar_pax_final_values_and_gnu_raw_names() {
    let mut bytes = Vec::new();
    let fields = pax_record("uid", "bad")
        + &pax_record("uid", "-2")
        + &pax_record("mtime", "-1.2345678901")
        + &pax_record("path", "pax.zone");
    member(&mut bytes, b'x', b"pax", fields.as_bytes(), |_| {});
    member(&mut bytes, b'L', b"gnu", b"\0ignored", |_| {});
    member(&mut bytes, 0, b"raw", b"", |_| {});
    member(&mut bytes, b'x', b"pax", fields.as_bytes(), |_| {});
    member(&mut bytes, b'L', b"gnu", b"\xff/us.zone\0ignored", |_| {});
    member(&mut bytes, 0, b"raw", b"", |_| {});
    assert_eq!(
        walk(&bytes).unwrap(),
        [b"pax.zone".to_vec(), b"\xff/us.zone".to_vec()]
    );
    for (field, value) in [
        ("gid", "9223372036854775808"),
        ("atime", "1.12x"),
        ("mtime", ".1"),
        ("ctime", "1.2.3"),
        ("size", "-1"),
    ] {
        let mut bytes = Vec::new();
        member(
            &mut bytes,
            b'x',
            b"pax",
            pax_record(field, value).as_bytes(),
            |_| {},
        );
        member(&mut bytes, 0, b"raw", b"", |_| {});
        assert!(
            input_failure(&walk(&bytes).unwrap_err()).is_some(),
            "{field}"
        );
    }
}

#[test]
fn tar_limits_special_headers_before_reading_and_charges_skipped_members() {
    let mut bytes = Vec::new();
    member(&mut bytes, b'L', b"gnu", b"", |h| {
        h[124..136].copy_from_slice(format!("{:011o}\0", MAX_RECORD + 1).as_bytes());
    });
    assert!(walk(&bytes)
        .unwrap_err()
        .to_string()
        .contains("archive header limit"));
    bytes.clear();
    member(&mut bytes, b'0', b"skip", b"body", |_| {});
    let budget = Decoded::new();
    budget.left.set(515);
    let input = budget.reader(bytes.as_slice(), &CancellationToken::new());
    let error = tar_entries::walk(input, &budget, |_, _, _| Ok(())).unwrap_err();
    assert!(input_failure(&error).is_some());
}

#[test]
fn mixed_zone_replaces_both_family_revisions() {
    let f = Fixture::new();
    let path = f.0.join("zones");
    tar_fixture(
        &path,
        &[
            (b'0', "us.zone", b"192.0.2.0/24\n2001:db8::/32\n", None),
            (b'0', "US.zone", b"198.51.100.0/24\n2001:db8:1::/48\n", None),
        ],
    );
    let mut root = Root::open(&f.0).unwrap();
    let mut records = Records::create(&f.0).unwrap();
    component(
        &mut root,
        FeedName::new("test").unwrap(),
        &source("ipdeny_country_tar_gz", "geoip", Family::Both).provider_inputs[0],
        &path,
        &mut records,
        &Decoded::new(),
        &CancellationToken::new(),
    )
    .unwrap();
    records.finish().unwrap();
    assert_eq!(records.revisions, [[2, 2]]);
    let mut rows = File::open(&records.path).unwrap();
    for family in [4, 6, 4, 6] {
        let row = crate::provider::records::Row::read(&mut rows)
            .unwrap()
            .unwrap();
        assert_eq!(row.family, family);
    }
}

fn decode_zip(
    bytes: &[u8],
    budget: &Decoded,
    cancel: &CancellationToken,
) -> io::Result<Vec<Label>> {
    let f = Fixture::new();
    let path = f.0.join("input.zip");
    fs::write(&path, bytes)?;
    let mut root = Root::open(&f.0)?;
    let mut records = Records::create(&f.0)?;
    component(
        &mut root,
        FeedName::new("test").unwrap(),
        &source("ipip_country_zip", "geoip", Family::Both).provider_inputs[0],
        &path,
        &mut records,
        budget,
        cancel,
    )?;
    Ok(records.labels)
}

fn stored() -> Vec<u8> {
    let f = Fixture::new();
    let path = f.0.join("input.zip");
    zip_fixture(
        &path,
        &[("X/country.txt", "192.0.2.0/24 us\n"), ("skip", "ignored")],
    );
    fs::read(path).unwrap()
}

fn directory(bytes: &[u8]) -> usize {
    bytes.windows(4).position(|b| b == b"PK\x01\x02").unwrap()
}

#[test]
fn zip_gap_prefix_raw_names_and_zip64_disk_sentinel() {
    let mut bytes = stored();
    let dir = directory(&bytes);
    bytes[30] = 0xff;
    bytes[dir + 46] = 0xff;
    bytes[dir + 34..dir + 36].fill(0xff);
    bytes[dir + 30] = 8;
    bytes.splice(dir + 46 + 13..dir + 46 + 13, [1, 0, 4, 0, 0, 0, 0, 0]);
    let footer = bytes.len() - 22;
    bytes[footer + 12] += 8;
    let mut gap = bytes.clone();
    gap.splice(footer..footer, *b"gap");
    let mut prefix = b"prefix".to_vec();
    prefix.extend(&bytes);
    let mut stripped = bytes.clone();
    for at in [dir + 42, dir + 46 + 13 + 8 + 42, footer + 16] {
        stripped[at] += 6;
    }
    for input in [gap, prefix, stripped] {
        assert_eq!(
            decode_zip(&input, &Decoded::new(), &CancellationToken::new()).unwrap(),
            [Label::Country("US".into())]
        );
    }
    bytes[dir + 46 + 13 + 4] = 1;
    assert!(input_failure(
        &decode_zip(&bytes, &Decoded::new(), &CancellationToken::new()).unwrap_err()
    )
    .is_some());
}

#[test]
fn zip_skips_still_check_crc_size_and_total_budget() {
    let bytes = stored();
    let skipped = directory(&bytes) + 46 + 13;
    let mut concealed = bytes.clone();
    let footer = concealed.len() - 22;
    concealed[footer + 8] = 1;
    concealed[footer + 10] = 1;
    concealed[footer + 12] = 46 + 13;
    assert!(input_failure(
        &decode_zip(&concealed, &Decoded::new(), &CancellationToken::new()).unwrap_err()
    )
    .is_some());
    for offset in [16, 24] {
        let mut broken = bytes.clone();
        broken[skipped + offset] ^= 1;
        let err = decode_zip(&broken, &Decoded::new(), &CancellationToken::new()).unwrap_err();
        assert!(input_failure(&err).is_some());
    }
    let budget = Decoded::new();
    budget.left.set(17);
    let err = decode_zip(&bytes, &budget, &CancellationToken::new()).unwrap_err();
    assert!(err.to_string().contains("decoded-byte limit"));
}

#[test]
fn cancellation_during_directory_scan_and_buffered_drains_is_operational() {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    let polls = AtomicUsize::new(0);
    let token =
        CancellationToken::from_poll(Arc::new(move || polls.fetch_add(1, Ordering::Relaxed) >= 3));
    let err = decode_zip(&stored(), &Decoded::new(), &token).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::Interrupted);
    assert!(input_failure(&err).is_none());
    let mut reader = Decoded::new().reader(io::repeat(0), &token);
    let err = io::copy(&mut reader, &mut io::sink()).unwrap_err();
    assert_eq!(
        errors::restore_cancel(err).kind(),
        io::ErrorKind::Interrupted
    );
}

#[test]
fn asn_text_rejects_quoted_addresses_and_unsigned_signs() {
    let f = Fixture::new();
    let mut records = Records::create(&f.0).unwrap();
    let cancel = CancellationToken::new();
    for (format, row) in [
        ("caida_prefix2as", "\"192.0.2.0\" 24 64512"),
        ("caida_prefix2as", "192.0.2.0 +24 64512"),
        ("caida_prefix2as", "192.0.2.0 24 +64512_64513"),
        (
            "iptoasn_combined_tsv",
            "\"192.0.2.0\"\t192.0.2.1\t64512\tUS\tExample",
        ),
        (
            "iptoasn_combined_tsv",
            "192.0.2.0\t\"192.0.2.1\"\t64512\tUS\tExample",
        ),
        (
            "iptoasn_combined_tsv",
            "192.0.2.0\t192.0.2.1\t+64512\tUS\tExample",
        ),
    ] {
        let config = source(format, "asn", Family::Both);
        let err = text(
            row.as_bytes(),
            &config.provider_inputs[0],
            &mut records,
            &cancel,
        )
        .unwrap_err();
        assert!(input_failure(&err).is_some(), "{row}");
    }
    assert!(records.labels.is_empty());
    let config = source("iptoasn_combined_tsv", "asn", Family::Both);
    text(
        b"192.0.2.0 \t 192.0.2.1 \t 0064512 \tUS\tExample".as_slice(),
        &config.provider_inputs[0],
        &mut records,
        &cancel,
    )
    .unwrap();
    assert_eq!(records.labels, [Label::Asn(64512, "Example".into())]);
}

#[test]
fn geography_skips_signed_numbers_and_keeps_quoted_fields() {
    let f = Fixture::new();
    let mut records = Records::create(&f.0).unwrap();
    let numeric = source("ip2location_country_zip", "geoip", Family::Ipv4);
    csv(
        b"+1,2,CA,Canada\n1,+2,CA,Canada\n\"001\",\"002\",US,Example\n".as_slice(),
        &numeric.provider_inputs[0],
        &mut records,
    )
    .unwrap();
    assert_eq!(records.skipped, 2);
    assert_eq!(records.labels, [Label::Country("US".into())]);
    let dbip = source("dbip_country_csv", "geoip", Family::Ipv4);
    csv(
        b"\"\"\"192.0.2.1\"\"\",\"192.0.2.2\",CA\n".as_slice(),
        &dbip.provider_inputs[0],
        &mut records,
    )
    .unwrap();
    assert_eq!(records.labels[1], Label::Country("CA".into()));
    assert!(token("\"192.0.2.0/24\"").is_some());
    assert!(token("192.0.2.0/+24").is_none());
    assert!(token("\"192.0.2.0\"/24").is_none());
}

#[test]
fn geolite_validates_reversed_ranges_before_the_location_join() {
    for (fields, rejected) in [
        ("9,,,0,0", true),
        (",9,,0,0", true),
        (",,9,0,0", true),
        (",,,1,0", true),
        (",,,0,0", false),
    ] {
        let f = Fixture::new();
        let path = f.0.join("geo.zip");
        let blocks = format!(
            "network,id,registered,represented,anonymous,satellite\n192.0.2.2-192.0.2.1,{fields}\n"
        );
        zip_fixture(&path, &[
            ("GeoLite2-Country-Blocks-IPv4.csv", &blocks),
            ("GeoLite2-Country-Locations-en.csv", "id,locale,continent,continent_name,country,country_name\n1,en,NA,America,US,Example\n"),
        ]);
        let mut records = Records::create(&f.0).unwrap();
        let config = source("maxmind_country_csv", "geoip", Family::Ipv4);
        let result = archives::zip(
            File::open(&path).unwrap(),
            &config.provider_inputs[0],
            &mut records,
            &Decoded::new(),
            &CancellationToken::new(),
        );
        if rejected {
            assert_eq!(
                input_failure(&result.unwrap_err()),
                Some("reversed provider range"),
                "{fields}"
            );
        } else {
            result.unwrap();
        }
    }
}

#[test]
fn ipv6_zone_ignores_bare_ipv4_and_ipv4_prefixes() {
    let dir = Fixture::new();
    let mut records = Records::create(&dir.0).unwrap();
    let id = records.label(Label::Country("CA".into())).unwrap();
    archives::zones(
        &b"192.0.2.1\n192.0.2.0/24\n2001:db8:: / 32\n"[..],
        Family::Ipv6,
        id,
        &mut records,
        &CancellationToken::new(),
    )
    .unwrap();
    let mut rows = records.open().unwrap();
    let row = crate::provider::records::Row::read(&mut rows)
        .unwrap()
        .unwrap();
    assert_eq!(row.from, 0x20010db8_u128 << 96);
    assert!(crate::provider::records::Row::read(&mut rows)
        .unwrap()
        .is_none());
}
