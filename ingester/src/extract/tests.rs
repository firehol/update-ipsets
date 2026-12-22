use super::*;
use std::collections::BTreeMap;
fn run(name: &str, args: &[(&str, &str)], input: &[u8]) -> io::Result<Vec<u8>> {
    let step = ProcessorStep {
        name: name.into(),
        args: args
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    };
    let mut reader = Pipeline::new(&[step])?.reader(input);
    let mut result = Vec::new();
    reader.read_to_end(&mut result)?;
    Ok(result)
}
#[test]
fn byte_preservation_and_stage_bom() {
    let input = b"\xef\xbb\xbf #banner\r\n\t\xff  1.2.3.4 #x\n";
    assert_eq!(run("cat", &[], input).unwrap(), input);
    assert_eq!(
        run("remove_comments", &[], input).unwrap(),
        b"\xff 1.2.3.4\n"
    );
    let steps = [
        ProcessorStep {
            name: "cut_delimiter".into(),
            args: BTreeMap::from([
                ("delimiter".into(), "|".into()),
                ("field".into(), "2".into()),
            ]),
        },
        ProcessorStep {
            name: "remove_comments".into(),
            args: BTreeMap::new(),
        },
    ];
    let mut reader = Pipeline::new(&steps)
        .unwrap()
        .reader(b"x|\xef\xbb\xbf1.2.3.4\n".as_slice());
    let mut result = Vec::new();
    reader.read_to_end(&mut result).unwrap();
    assert_eq!(result, b"1.2.3.4\n");
}
#[test]
fn extractor_aliases_and_consumed_boundaries() {
    for name in ["extract_ipv4", "extract_ipv4_from_any_file"] {
        assert_eq!(
            run(name, &[], b"1.2.3.4 2.3.4.5 3.4.5.6\n").unwrap(),
            b"1.2.3.4\n3.4.5.6\n"
        );
    }
    for name in [
        "extract_ipv4_cidr",
        "extract_cidr",
        "extract_ipv4_cidr_from_any_file",
    ] {
        assert_eq!(run(name, &[], b"x 1.2.3.4/24\n").unwrap(), b"1.2.3.4/24\n");
    }
    assert_eq!(
        run(
            "dshield_parser",
            &[],
            b"Start End Prefix\n1.2.3.0 1.2.3.255 24\n"
        )
        .unwrap(),
        b"1.2.3.0/24\n"
    );
}
#[test]
fn field_and_suffix_contracts() {
    assert_eq!(
        run(
            "cut_delimiter",
            &[("delimiter", "::"), ("field", "2")],
            b"a:: 1.2.3.4 ::z\n"
        )
        .unwrap(),
        b"1.2.3.4\n"
    );
    assert!(run("cut_delimiter", &[("field", "0")], b"").is_err());
    assert_eq!(
        run("append_slash32", &[], b" 1.2.3.4 comment\n1.2.3.0/24\n").unwrap(),
        b"1.2.3.4/32\n1.2.3.0/24\n"
    );
    assert_eq!(
        run(
            "subnet_to_bitmask",
            &[],
            b"bad/255.255.255.0\n1.2.3.4/0.0.0.0\n1.2.3.4/255.0.255.0\n"
        )
        .unwrap(),
        b"bad/24\n1.2.3.4/0\n1.2.3.4/255.0.255.0\n"
    );
}
#[test]
fn family_quirks_are_preserved() {
    assert_eq!(
        run(
            "filter_net4",
            &[],
            b"2001:db8::/64\n1.2.3.4/32\n0.0.0.0/0\n"
        )
        .unwrap(),
        b"2001:db8::/64\n"
    );
    assert_eq!(
        run("filter_ip4", &[], b"::ffff:1.2.3.4\n2001:db8::1\n").unwrap(),
        b"::ffff:1.2.3.4\n"
    );
    assert_eq!(
        run("filter_invalid4", &[], b"bad/0\n0.0.0.0\n0.0.0.0/8\n").unwrap(),
        b"0.0.0.0/8\n"
    );
}
#[test]
fn gzip_members_and_corruption() {
    use std::io::Write;
    let compress = |data: &[u8]| {
        let mut w = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        w.write_all(data).unwrap();
        w.finish().unwrap()
    };
    let mut bytes = compress(b"1.2.3.4\n");
    bytes.extend(compress(b"2.3.4.5\n"));
    assert_eq!(run("gunzip", &[], &bytes).unwrap(), b"1.2.3.4\n2.3.4.5\n");
    bytes.pop();
    assert!(run("gunzip", &[], &bytes).is_err());
}
#[test]
fn stage_limit_checks_exact_eof() {
    let mut reader = Reader::raw(b"abcd".as_slice());
    reader.remaining = 4;
    assert_eq!(io::copy(&mut reader, &mut io::sink()).unwrap(), 4);
    let mut reader = Reader::raw(b"abcde".as_slice());
    reader.remaining = 4;
    assert!(io::copy(&mut reader, &mut io::sink()).is_err());
}

#[test]
fn input_rejections_never_reclassify_storage_errors() {
    struct Broken(io::ErrorKind);
    impl Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::new(self.0, "injected storage failure"))
        }
    }
    for kind in [
        io::ErrorKind::InvalidData,
        io::ErrorKind::UnexpectedEof,
        io::ErrorKind::Other,
    ] {
        for names in [
            vec!["gunzip"],
            vec!["remove_comments", "gunzip"],
            vec!["gunzip", "gunzip"],
            vec!["json_path"],
        ] {
            let steps: Vec<_> = names
                .iter()
                .map(|name| ProcessorStep {
                    name: (*name).into(),
                    args: BTreeMap::from([("path".into(), "$.values[*]".into())]),
                })
                .collect();
            let error = Pipeline::new(&steps)
                .unwrap()
                .reader(Broken(kind))
                .read_to_end(&mut Vec::new())
                .unwrap_err();
            assert!(input_failure(&error).is_none(), "{names:?}: {error}");
            assert_eq!(error.kind(), kind);
        }
    }
    for (name, args, input) in [
        ("gunzip", vec![], b"broken".as_slice()),
        (
            "json_path",
            vec![("path", "$.values[*]")],
            b"not-json".as_slice(),
        ),
        ("unzip", vec![], b"not-zip".as_slice()),
    ] {
        let error = run(name, &args, input).unwrap_err();
        assert!(input_failure(&error).is_some(), "{name}: {error}");
    }
    let shape_error =
        run("json_path", &[("path", "$.values.ip")], br#"{"values":[]}"#).unwrap_err();
    assert!(input_failure(&shape_error).is_some());
    let error = Pipeline::new(&[ProcessorStep {
        name: "json_path".into(),
        args: BTreeMap::new(),
    }])
    .err()
    .unwrap();
    assert!(input_failure(&error).is_none());
}

#[test]
#[ignore = "explicit 64MiB materialization and 500MiB expansion resource gate"]
fn production_resource_boundaries() {
    use std::io::Write;
    let stage = |name: &str| {
        Pipeline::new(&[ProcessorStep {
            name: name.into(),
            args: BTreeMap::new(),
        }])
        .unwrap()
    };
    for extra in [0, 1] {
        let input = b"\"1.2.3.4\""
            .as_slice()
            .chain(io::repeat(b' ').take(MATERIALIZE_LIMIT as u64 - 9 + extra));
        let mut reader = Pipeline::new(&[ProcessorStep {
            name: "json_path".into(),
            args: BTreeMap::from([("path".into(), "$".into())]),
        }])
        .unwrap()
        .reader(input);
        let result = io::copy(&mut reader, &mut io::sink());
        if extra == 0 {
            assert_eq!(result.unwrap(), 8);
        } else {
            assert!(input_failure(&result.unwrap_err()).is_some());
        }
        let field_limit = (MATERIALIZE_LIMIT - std::mem::size_of::<Vec<u8>>()) as u64;
        let input = io::repeat(b'a')
            .take(field_limit + extra)
            .chain(b"\n".as_slice());
        let result = io::copy(&mut stage("csv_column").reader(input), &mut io::sink());
        if extra == 0 {
            assert_eq!(result.unwrap(), field_limit + 1);
        } else {
            assert!(input_failure(&result.unwrap_err()).is_some());
        }
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        io::copy(
            &mut io::repeat(b'x').take(STAGE_LIMIT + extra),
            &mut encoder,
        )
        .unwrap();
        encoder.flush().unwrap();
        let compressed = encoder.finish().unwrap();
        let result = io::copy(
            &mut stage("gunzip").reader(compressed.as_slice()),
            &mut io::sink(),
        );
        if extra == 0 {
            assert_eq!(result.unwrap(), STAGE_LIMIT);
        } else {
            assert!(input_failure(&result.unwrap_err()).is_some());
        }
    }
}

#[test]
#[ignore = "explicit 64MiB ZIP materialization resource gate"]
fn archive_materialization_boundary() {
    for extra in [0, 1] {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        writer
            .start_file(
                "entry.txt",
                zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated),
            )
            .unwrap();
        io::copy(
            &mut io::repeat(b'x').take(MATERIALIZE_LIMIT as u64 + extra),
            &mut writer,
        )
        .unwrap();
        let compressed = writer.finish().unwrap().into_inner();
        let pipeline = Pipeline::new(&[ProcessorStep {
            name: "unzip".into(),
            args: BTreeMap::new(),
        }])
        .unwrap();
        let result = io::copy(&mut pipeline.reader(compressed.as_slice()), &mut io::sink());
        if extra == 0 {
            assert_eq!(result.unwrap(), MATERIALIZE_LIMIT as u64);
        } else {
            assert!(input_failure(&result.unwrap_err()).is_some());
        }
    }
}

#[test]
#[ignore = "explicit structured-decoder amplification resource measurement"]
fn structured_decoder_resource_amplification() {
    const VALUES: usize = 4_000_000;
    let input = format!("[{}0]", "0,".repeat(VALUES - 1));
    let pipeline = Pipeline::new(&[ProcessorStep {
        name: "json_path".into(),
        args: BTreeMap::from([("path".into(), "$[*]".into())]),
    }])
    .unwrap();
    assert_eq!(
        io::copy(&mut pipeline.reader(input.as_bytes()), &mut io::sink()).unwrap(),
        (VALUES * 2) as u64
    );
    drop(input);
    let input = format!("{}\n", ",".repeat(1_999_999));
    let pipeline = Pipeline::new(&[ProcessorStep {
        name: "csv_column".into(),
        args: BTreeMap::new(),
    }])
    .unwrap();
    assert_eq!(
        io::copy(&mut pipeline.reader(input.as_bytes()), &mut io::sink()).unwrap(),
        0
    );
    drop(input);
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for index in 0..50_000 {
        writer
            .start_file(
                format!("entry-{index}"),
                zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Stored),
            )
            .unwrap();
    }
    let archive = writer.finish().unwrap().into_inner();
    let pipeline = Pipeline::new(&[ProcessorStep {
        name: "unzip".into(),
        args: BTreeMap::new(),
    }])
    .unwrap();
    assert_eq!(
        io::copy(&mut pipeline.reader(archive.as_slice()), &mut io::sink()).unwrap(),
        0
    );
}

#[test]
fn px1_reads_large_members_by_record_and_rejects_late_errors() {
    use std::io::Write;
    let archive = |count, tail: &[u8]| {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        writer
            .start_file(
                "IP2PROXY-LITE-PX1.CSV",
                zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated),
            )
            .unwrap();
        let padding = [b'x'; 65536];
        for _ in 0..count {
            writer.write_all(b"1,2,").unwrap();
            writer.write_all(&padding).unwrap();
            writer.write_all(b"\n").unwrap();
        }
        writer.write_all(tail).unwrap();
        writer.finish().unwrap().into_inner()
    };
    let name = "ip2location_ip2proxy_px1lite";
    let count = MATERIALIZE_LIMIT / 65536;
    let result = run(name, &[], &archive(count, b"+1,2\n1,+2\n3,3\n")).unwrap();
    let mut expected = b"0.0.0.1-0.0.0.2\n".repeat(count);
    expected.extend_from_slice(b"0.0.0.3\n");
    assert_eq!(result, expected);
    let error = run(name, &[], &archive(1, b"\"unclosed")).unwrap_err();
    assert!(input_failure(&error).is_some());
}

#[test]
fn structured_input_rejects_html_only_at_document_start() {
    for name in [
        "xml_tag",
        "csv_column",
        "parse_uscert_csv",
        "parse_cvs_clean_mx_phishing",
    ] {
        for body in [
            b"\xef\xbb\xbf \n<!DoCtYpE  HTML>\n".as_slice(),
            b"<!-- this comment\ncontinues -->\n<!DOCTYPE\nhtml>",
            b"<?xml version='1.0'\n?>\n<!--banner-->\n<html>",
            b"  <Html lang='en'>",
        ] {
            let error = run(name, &[], body).unwrap_err();
            assert_eq!(
                input_failure(&error),
                Some("unexpected HTML document in structured feed"),
                "{name}: {error}"
            );
        }
    }
    assert!(run("xml_tag", &[], b"<?xml version='1.0'?><!--header--><html>").is_err());
    for input in [
        b"<feed/>".as_slice(),
        b"<htmlish/>",
        b"<rss><html/></rss>",
        b"",
    ] {
        assert!(run("xml_tag", &[], input).unwrap().is_empty());
    }
    assert_eq!(
        run("extract_ipv4", &[], b"<html>1.2.3.4</html>").unwrap(),
        b"1.2.3.4\n"
    );
    assert!(run("csv_column", &[], b"header,value\n<html>,value\n").is_ok());
}
