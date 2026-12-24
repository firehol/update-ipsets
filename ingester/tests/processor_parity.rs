//! Opt-in comparisons against the unchanged production Go RunStream path.
use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Read, Write},
    process::{Command, Stdio},
};
use update_ipsets_ingester::{catalog::ProcessorStep, extract::Pipeline};
#[test]
#[ignore = "requires built production Go processor oracle in INGESTER_PROCESSOR_ORACLE"]
fn production_streaming_parity() {
    let executable =
        std::env::var_os("INGESTER_PROCESSOR_ORACLE").expect("build tests/reference first");
    let mut child = Command::new(executable)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut check = |name: &str, args: &[(&str, &str)], body: &[u8]| {
        let step = ProcessorStep {
            name: name.into(),
            args: args
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<BTreeMap<_, _>>(),
        };
        serde_json::to_writer(
            &mut input,
            &serde_json::json!({"Steps":[step],"Input":body}),
        )
        .unwrap();
        input.write_all(b"\n").unwrap();
        input.flush().unwrap();
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        let reference: serde_json::Value = serde_json::from_str(&line).unwrap();
        let actual = Pipeline::new(&[step]).and_then(|pipeline| {
            let mut out = Vec::new();
            pipeline.reader(body).read_to_end(&mut out)?;
            Ok(out)
        });
        assert_eq!(
            actual.is_err(),
            reference["Failed"].as_bool().unwrap(),
            "{name} {args:?} error mismatch"
        );
        if let Ok(actual) = actual {
            let expected = reference["Output"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|n| n.as_u64().unwrap() as u8)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            assert_eq!(actual, expected, "{name} {args:?}, input={body:?}");
        }
    };
    let common=b"\xef\xbb\xbf#banner\r\n 1.2.3.4  x #tail\r\n\xff1.2.3.4\n1.2.3.4 2.3.4.5 3.4.5.6\n1.2.3.0/24\n0.0.0.0\n0.0.0.0/0\n1.2.3.4/032\n1.2.3.4/00\n::ffff:1.2.3.4\n::ffff:1.2.3.4/96\n2001:db8::1\n2001:db8::/64\n";
    for name in [
        "",
        "cat",
        "passthrough",
        "$CAT_CMD",
        "remove_comments",
        "remove_comments_semi",
        "remove_comments_semi_colon",
        "trim",
        "dshield_format",
        "dshield_parser",
        "torproject_exits",
        "dataplane_column3",
        "remove_slash32",
        "remove_slash128",
        "append_slash32",
        "append_slash128",
        "extract_ipv4",
        "extract_ipv4_from_any_file",
        "extract_ipv4_cidr",
        "extract_cidr",
        "extract_ipv4_cidr_from_any_file",
        "subnet_to_cidr",
        "subnet_to_bitmask",
        "filter_ip4",
        "filter_net4",
        "filter_all4",
        "filter_invalid4",
        "filter_ip6",
        "filter_net6",
        "filter_all6",
        "snort_rules",
        "snort_alert_rules_to_ipv4",
        "pix_deny_rules",
        "pix_deny_rules_to_ipv4",
    ] {
        check(name, &[], common);
    }
    for name in ["csv_column", "csv_comma_first_column"] {
        for body in [
            b"#comment\n\"a\"b\",x\n".as_slice(),
            b"\"a\r\nb\",x\n1\r2,y\n\"unterminated",
            b"\xef\xbb\xbfa,b\n,,x\n",
        ] {
            check(name, &[], body);
            check(name, &[("index", "2")], body);
        }
    }
    for name in ["grep", "grep_not"] {
        for pattern in [
            r"\d+",
            r"\s",
            r"\w+",
            r"\bX\b",
            r"\Qfoo.bar\E",
            r"\141",
            r".{2}",
            r"[a&&b]",
            r"[a~~b]",
            r"[a[b]",
            r"[[:digit:]]",
        ] {
            check(
                name,
                &[("pattern", pattern)],
                "٣\nЖ\nX\n\u{b}\n\u{a0}\na\nfoo.bar\n".as_bytes(),
            );
        }
        check(
            name,
            &[
                ("pattern", "UPPER"),
                ("literal", "false"),
                ("case_insensitive", "false"),
            ],
            b"upper\n",
        );
    }
    check(
        "cut_delimiter",
        &[("delimiter", "::"), ("field", "2")],
        b"x:: 1.2.3.4 ::z\n",
    );
    check("subnet_to_cidr", &[], b"1.2.3.0/::ffff:255.255.255.0\n");
    check(
        "snort_rules",
        &[],
        b"alert ] [1.2.3.4]\nalert [1.2.3.4, 2.3.4.5]\n",
    );
    check(
        "pix_deny_rules",
        &[],
        b"access-list x deny ip 1.2.3.4 255.255.255.0 deny ip host 2.3.4.5\n",
    );
    for name in [
        "regex",
        "parse_cleantalk",
        "parse_ipblacklistcloud",
        "parse_graphiclineweb",
        "botscout_filter",
        "parse_maxmind_proxy_fraud",
    ] {
        check(name, if name=="regex" { &[("pattern",r"(1\.2\.3\.4)")][..] } else { &[] }, b"<x> 1.2.3.4 </x><x>1.2.3.4/24</x><a href='/ipcheck.htm?ip=x'>1.2.3.4</a>high-risk-ip-sample/1.2.3.4 high-risk-ip-sample/1.2.3.4");
    }
    for name in [
        "xml_tag",
        "parse_xml_clean_mx",
        "xml_rss_title_resolve",
        "parse_rss_rosinstrument",
        "xml_rss_proxy",
        "parse_rss_proxy",
        "xml_rss_title",
        "parse_php_rss",
        "dshield_api_xml",
        "parse_dshield_api",
    ] {
        check(name,&[],b"<ipfoo>001.002.003.004</ip><ip>1.2.3.4&amp;amp;</ip><title>1.2.3.4:80|text</title><prx:ip>2001:db8::1</prx:ip>");
    }
    for name in [
        "parse_cta_cryptowall",
        "parse_cvs_clean_mx_phishing",
        "parse_client9_ipcat_datacenters",
    ] {
        check(name, &[], b"1.2.3.4,2.3.4.5,3.4.5.6,a,b,c,d,e,f,x|y\n");
        check(name, &[], b"\"a\"b\",x\n");
    }
    check(
        "json_path",
        &[("path", "$.values[*]")],
        br#"{"values":["1.2.3.4",null,true,123,1e21,1e-8]}"#,
    );
    check(
        "json_paths",
        &[("paths", "$.b.*, $.a[1]")],
        br#"{"a":["x","1.2.3.4"],"b":{"z":"2.3.4.5","a":"3.4.5.6"}}"#,
    );
    check(
        "blueliv_parser",
        &[],
        br#"{"crimeServers":[null,{"ip":"1.2.3.4"},{"ip":null},{"ip":"NULL"}]}"#,
    );
    check(
        "parse_uscert_csv",
        &[],
        b"\"1.2.3.4\",IP Watchlist\r\nnot-a-watchlist\n",
    );
    let compress = |data: &[u8]| {
        let mut writer = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        writer.write_all(data).unwrap();
        writer.finish().unwrap()
    };
    let gzip = compress(b"Proxy:1.2.3.4-2.3.4.5:trailing\nOther:3.4.5.6-4.5.6.7\n");
    for name in [
        "gunzip",
        "p2p_blocklist",
        "p2p_gz",
        "p2p_blocklist_ips",
        "p2p_gz_ips",
        "p2p_blocklist_proxy",
        "p2p_gz_proxy",
        "gz_proxyrss",
    ] {
        check(name, &[], &gzip);
        check(name, &[], b"broken gzip");
    }
    let archive = |entries: &[(&str, &[u8])]| {
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, body) in entries {
            writer
                .start_file(
                    *name,
                    zip::write::SimpleFileOptions::default()
                        .compression_method(zip::CompressionMethod::Deflated),
                )
                .unwrap();
            writer.write_all(body).unwrap();
        }
        writer.finish().unwrap().into_inner()
    };
    let zipped = archive(&[("first", b"1.2.3.4,2.3.4.5\r\n"), ("second", b"3.4.5.6\n")]);
    for name in [
        "unzip",
        "unzip_and_extract",
        "unzip_csv",
        "unzip_and_split_csv",
    ] {
        check(name, &[], &zipped);
        check(name, &[("file", "second")], &zipped);
        check(name, &[], b"broken archive");
    }
    check(
        "ip2location_ip2proxy_px1lite",
        &[],
        &archive(&[(
            "IP2PROXY-LITE-PX1.CSV",
            b"+1,2\n1,+2\n16909060,16909060\n16909060,33752069\n",
        )]),
    );
    for name in ["hostname_resolve", "hostname_resolver"] {
        check(
            name,
            &[("threads", "2")],
            b"1.2.3.4\n2001:db8::1\na-b\nname/path\nlocalhost\n",
        );
    }
    check("hphosts2ips", &[], b"127.0.0.1 localhost a-b #comment\n");
    check(
        "json_path",
        &[("path", "$")],
        br#"{"value":"<&>","number":123.0,"large":1e21,"tiny":1e-8}"#,
    );
    for body in [
        br#"{"values":["\ud800","\udc00","\ud800\u0061","\ud800\udc00","\\ud800"]}"#.as_slice(),
        b"{\"values\":[\"\xff\xfe\"]}",
        br#"{"values":["1.2.3.4"],"values":["2.3.4.5"]}"#,
    ] {
        check("json_path", &[("path", "$.values[*]")], body);
    }
    for body in [
        br#"{"crimeServers":[{"ip":"1.2.3.4","ip":"2.3.4.5"}]}"#.as_slice(),
        br#"{"CRIMESERVERS":[{"IP":"1.2.3.4"}]}"#,
        br#"{"crimeServers":[{"ip":"1.2.3.4"}],"crimeServers":[{}]}"#,
        br#"{"crimeServers":[{"ip":"1.2.3.4"}],"crimeServers":[null]}"#,
        br#"{"crimeServers":[{"ip":"1.2.3.4"}],"crimeServers":null,"crimeServers":[{}]}"#,
        br#"{"crimeServers":[{"ip":"1.2.3.4"},{"ip":"2.3.4.5"}],"crimeServers":[{}],"crimeServers":[{},{}]}"#,
        br#"{"crimeServers":[{"ip":"\ud800"}]}"#,
        br#"{"crimeServers":[{"ip":"1.2.3.4"}],"crimeServers":[],"crimeServers":[{}]}"#,
    ] { check("blueliv_parser", &[], body); }
    check("regex", &[("pattern", "(.)")], b"A\xffB\xe2\x82C\xc3\xa9");
    check(
        "regex",
        &[("pattern", r"(\x{FFFD})")],
        b"\xff\xef\xbf\xbd\xfe",
    );
    check("xml_tag", &[("tag", "x")], b"<x>\xff\xe2\x82\xc3\xa9</x>");
    for pattern in [
        "a{1000}",
        "a{1001}",
        "a{0,1001}",
        "a{1001,}",
        "(a{10}){100}",
        "(a{10}){101}",
        "(a{1000}){0}",
        "(a{1000}){0,}",
        "(a{1000}){0,2}",
        "a{01}",
        "a{1, 2}",
        "a{,3}",
        "a{1",
        "a{0,01}",
        "a{2,1}",
        "(?ii)a",
        "(?i-i)a",
        "(?)a",
        "(?x)a",
        "(?u)a",
        "(?-u)a",
        "(?R)a",
        "(?P<x>a)(?P<x>b)",
        "(?P<1>a)",
        "(?<1>a)",
        "(?P<é>a)",
        r"\<foo\>",
        r"\1",
        r"\11",
        r"\111",
        r"\0",
        r"\777",
        r"\Q{1001}(?x)\E",
        r"[\Qa\E]",
        r"\u0041",
        r"\U00000041",
    ] {
        check(
            "regex",
            &[("pattern", pattern)],
            b"aA ab <foo> a{01} a{1, 2} a{,3} a{1}\tI\0\xc7\xbf",
        );
    }
    for pattern in [
        r"\p{Cs}",
        r"\P{Cs}",
        r"[^\p{Cs}]",
        r"\p{ASCII}",
        r"\p{Assigned}",
        r"\p{ Greek }",
        r"\p{uppercase-letter}",
        r"\p{Emoji}",
        r"\p{White_Space}",
        r"\p{Script=Greek}",
        r"\p{sc:Greek}",
        r"\p{^Greek}",
        r"\P{^Greek}",
    ] {
        check(
            "regex",
            &[("pattern", pattern)],
            "Aα😀\u{fffd}\u{378}".as_bytes(),
        );
    }
    for pattern in [
        r"\x{D800}",
        r"[\x{D800}]",
        r"[^\x{D800}]",
        r"[a\x{D800}]",
        r"[\x{D800}-\x{E000}]",
        r"[\x{D7FF}-\x{DFFF}]",
        r"[\x{D800}-\x{DFFF}]",
        r"[a-\p{Cs}]",
        r"[\p{Cs}-a]",
        r"[\d-a]",
        r"[a-\d]",
        r"[--a]",
        r"[a-b-c]",
        r"[^^]",
        r"[[:alpha:]]",
    ] {
        check(
            "regex",
            &[("pattern", pattern)],
            "a-b^\u{d7ff}\u{e000}α\u{fffd}".as_bytes(),
        );
    }
    for pattern in [
        r"a(?i)*",
        r"a*(?U)*",
        r"a*(?U)*?",
        r"a*(?U)(?-U)*",
        r"(?i:a(?-i)*)A",
        r"a*(?i)*",
        r"a{2}(?i){2}",
        r"a*\Q\E*",
        r"a*(?i)?",
        r"a*\Q\E??",
        r"a*(?i)(?-i)*",
        r"x(a*)(?i)*",
        r"x\Qaa\E*(?i)*",
        r"(a+?)(?i)+",
        r"a*(?i)b*",
        r"a{100}(?i){11}",
        r"a{100}(?i){10}",
    ] {
        check("regex", &[("pattern", pattern)], b"xaaaaAAAA");
    }
    for (name, key) in [("csv_column", "index"), ("cut_delimiter", "field")] {
        for value in [
            "0",
            "-1",
            "+1",
            "01",
            "bad",
            "9223372036854775807",
            "9223372036854775808",
            "18446744073709551615",
        ] {
            check(name, &[(key, value)], b"a,b\nc,d\n");
        }
    }
    check("regex", &[("value", "([a-z]+)")], b"abc 123 def");
    check("grep", &[("value", "abc")], b"abc\ndef\n");
    check(
        "cut_delimiter",
        &[("value", "|"), ("field", "2")],
        b"abc|def\n",
    );
    for name in ["hostname_resolve", "hostname_resolver"] {
        check(name, &[("workers", "2")], b"1.2.3.4\nbad\0host\n2.3.4.5\n");
    }
    check("hphosts2ips", &[], b"127.0.0.1 bad\0host 1.2.3.4\n");
    check(
        "regex",
        &[("pattern", "(abc)"), ("value", "def")],
        b"abc def",
    );
    check(
        "grep",
        &[("pattern", "abc"), ("value", "def")],
        b"abc\ndef\n",
    );
    check(
        "cut_delimiter",
        &[("delimiter", "|"), ("value", ","), ("field", "2")],
        b"abc|def,ghi\n",
    );
    check("regex", &[], b"abc");
    check("json_path", &[], br#"{"a":"1.2.3.4"}"#);
    drop(input);
    assert!(child.wait().unwrap().success());
}

#[test]
#[ignore = "requires completed private catalog pass in INGESTER_PARITY_ROOT and Go oracle"]
fn downloaded_extraction_parity() {
    compare_cached(false, None);
}
#[test]
#[ignore = "requires copied private current sets and production Go oracle"]
fn downloaded_final_set_parity() {
    compare_cached(true, None);
}
#[test]
#[ignore = "requires a finished live round, matching private root and Go oracle"]
fn live_final_set_parity() {
    let dir =
        std::path::PathBuf::from(std::env::var_os("INGESTER_LIVE").expect("private directory"));
    let status: serde_json::Value =
        serde_json::from_reader(std::fs::File::open(dir.join("initial.json")).unwrap()).unwrap();
    assert_eq!(status["phase"], "stopped");
    compare_cached(true, Some((dir, status)));
}
fn compare_cached(final_sets: bool, live: Option<(std::path::PathBuf, serde_json::Value)>) {
    use sha2::{Digest, Sha256};
    use std::{fs::File, path::PathBuf};
    use update_ipsets_ingester::{catalog, layout::Root};
    let (path, config) = match &live {
        Some((dir, _)) => (dir.join("rust"), dir.join("config")),
        None => (
            PathBuf::from(std::env::var_os("INGESTER_PARITY_ROOT").expect("private root")),
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../configs/firehol"),
        ),
    };
    let root = Root::open(&path).expect("catalog pass must have released its root lock");
    let catalog = catalog::load(&config).unwrap();
    let mut child = Command::new(std::env::var_os("INGESTER_PROCESSOR_ORACLE").expect("Go oracle"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut checked = 0;
    let mut missing = 0;
    let mut failures = Vec::new();
    for (feed, source) in catalog.sources {
        let published = update_ipsets_ingester::store::state(&root, feed).unwrap();
        let body = root
            .path()
            .join("data/feeds")
            .join(feed.as_str())
            .join(published.as_ref().map_or("raw", |m| m.raw_file()));
        if let Some((_, status)) = &live {
            let row = &status["feeds"][feed.as_str()];
            if !matches!(row["status"].as_str(), Some("applied" | "unchanged")) {
                continue;
            }
            let stored = update_ipsets_ingester::store::state(&root, feed)
                .unwrap()
                .unwrap();
            let (_, digest) = stream_digest(File::open(&body).unwrap()).unwrap();
            assert_eq!(
                stored.receipt.hash,
                digest,
                "wrong cached body for {}",
                feed.as_str()
            );
        }
        if !body.try_exists().unwrap() {
            missing += 1;
            println!("{}: no cached body; not compared", feed.as_str());
            continue;
        }
        serde_json::to_writer(
            &mut input,
            &serde_json::json!({
                "Steps": source.processor, "InputPath": body, "HashOnly": true, "FinalSet": final_sets
            }),
        )
        .unwrap();
        input.write_all(b"\n").unwrap();
        input.flush().unwrap();
        let mut line = String::new();
        assert!(output.read_line(&mut line).unwrap() > 0, "oracle exited");
        let reference: serde_json::Value = serde_json::from_str(&line).unwrap();
        let actual = Pipeline::new(&source.processor).and_then(|pipeline| {
            if final_sets {
                use iprange_livedb::{ImmutableReader, RangeSource};
                let current = root.path().join("data/feeds").join(feed.as_str()).join(
                    published
                        .as_ref()
                        .map_or("current.ipv4.v4", |m| m.current_file()),
                );
                let reader = ImmutableReader::open(&current).map_err(std::io::Error::other)?;
                let mut source = reader
                    .named_feed_source_v4(feed.as_str())
                    .map_err(std::io::Error::other)?;
                let mut hash = Sha256::new();
                let mut length = 0u64;
                while let Some(batch) = source.next_batch().map_err(std::io::Error::other)? {
                    for range in batch {
                        hash.update(range.from.0.to_le_bytes());
                        hash.update(range.to.0.to_le_bytes());
                        length += 8;
                    }
                }
                let digest: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
                return Ok((length, digest));
            }
            stream_digest(pipeline.reader(BufReader::new(File::open(&body)?)))
        });
        let matches = match actual {
            Ok((length, digest)) => {
                reference["Failed"] == false
                    && reference["Length"].as_u64() == Some(length)
                    && reference["Digest"].as_str() == Some(&digest)
            }
            Err(_) => false,
        };
        if !matches {
            failures.push(feed.as_str().to_owned());
        }
        checked += 1;
        println!(
            "{}: comparison {}",
            feed.as_str(),
            if matches { "matches" } else { "MISMATCH" }
        );
    }
    drop(input);
    assert!(child.wait().unwrap().success());
    println!(
        "Comparison final_sets={final_sets}: checked={checked}, missing={missing}, mismatches={}",
        failures.len()
    );
    assert!(checked > 0, "no real bodies compared");
    assert!(failures.is_empty(), "comparison mismatches: {failures:?}");
}

fn stream_digest(mut reader: impl Read) -> std::io::Result<(u64, String)> {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    let mut length = 0u64;
    let mut buffer = [0u8; 65536];
    loop {
        let n = reader.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
        length += n as u64;
    }
    let digest: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    Ok((length, digest))
}
