//! Document transforms retain the production processor's narrow dialects.
use super::{csv, lines::trim, regexp, MATERIALIZE_LIMIT};
use crate::catalog::ProcessorStep;
use regex::bytes::Regex;
use std::{
    collections::BTreeSet,
    io::{self, Cursor, Read},
    net::{IpAddr, Ipv4Addr},
};
pub(super) enum Document {
    Captures(Regex, bool),
    Xml(Regex, &'static str),
    Zip(String, bool),
    Csv(&'static str),
    Json(Vec<Vec<String>>),
    Blueliv,
    Uscert,
    Proxy,
    Hostname(usize, bool),
}
fn arg<'a>(step: &'a ProcessorStep, key: &str) -> &'a str {
    step.args.get(key).map(|s| s.trim()).unwrap_or("")
}
fn error() -> io::Error {
    io::Error::other("invalid document processor configuration")
}
fn input_error() -> io::Error {
    super::invalid_body("invalid document processor input")
}
pub(super) fn read_bounded(reader: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut input = Vec::new();
    reader
        .take(MATERIALIZE_LIMIT as u64 + 1)
        .read_to_end(&mut input)?;
    if input.len() > MATERIALIZE_LIMIT {
        return Err(super::invalid_body(
            "document exceeds materialization limit",
        ));
    }
    Ok(input)
}
pub(super) fn emit(out: &mut Vec<u8>, value: &[u8]) -> io::Result<()> {
    let value = trim(value);
    if value.is_empty() {
        return Ok(());
    }
    if out.len().saturating_add(value.len()).saturating_add(1) > MATERIALIZE_LIMIT {
        return Err(super::invalid_body(
            "document output exceeds materialization limit",
        ));
    }
    out.extend_from_slice(value);
    out.push(b'\n');
    Ok(())
}
impl Document {
    pub(super) fn new(step: &ProcessorStep) -> io::Result<Option<Self>> {
        let octet = r"(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)";
        let ip = format!(r"{octet}(?:\.{octet}){{3}}");
        let regex = |pattern: &str| regexp::compile(pattern);
        Ok(Some(match step.name.as_str() {
            "regex" => {
                let mut pattern = arg(step, "pattern");
                if pattern.is_empty() {
                    pattern = arg(step, "value");
                }
                if pattern.is_empty() {
                    return Err(error());
                }
                Self::Captures(regex(pattern)?, false)
            }
            "parse_cleantalk" | "parse_ipblacklistcloud" => {
                Self::Captures(regex(&format!(r">\s*({ip})\s*<"))?, false)
            }
            "parse_graphiclineweb" => {
                Self::Captures(regex(&format!(r">({ip}(?:/(?:3[0-2]|[12]?\d))?)<"))?, false)
            }
            "botscout_filter" => Self::Captures(
                regex(r"<a[^>]*?/ipcheck\.htm\?ip=[^>]*>([^<]+)</a>")?,
                false,
            ),
            "parse_maxmind_proxy_fraud" => {
                Self::Captures(regex(&format!(r"high-risk-ip-sample/({ip})"))?, true)
            }
            "xml_rss_title_resolve" | "parse_rss_rosinstrument" => Self::xml("title", "resolve")?,
            "xml_rss_proxy" | "parse_rss_proxy" => Self::xml("prx:ip", "proxy")?,
            "xml_rss_title" | "parse_php_rss" => Self::xml("title", "title")?,
            "xml_tag" | "parse_xml_clean_mx" => Self::xml(
                if arg(step, "tag").is_empty() {
                    "ip"
                } else {
                    arg(step, "tag")
                },
                "tag",
            )?,
            "dshield_api_xml" | "parse_dshield_api" => Self::xml("ip", "dshield")?,
            "unzip" | "unzip_and_extract" => Self::Zip(arg(step, "file").into(), false),
            "unzip_csv" | "unzip_and_split_csv" => Self::Zip(String::new(), true),
            "parse_cta_cryptowall" => Self::Csv("cta"),
            "parse_cvs_clean_mx_phishing" => Self::Csv("phishing"),
            "parse_client9_ipcat_datacenters" => Self::Csv("client9"),
            "ip2location_ip2proxy_px1lite" => Self::Csv("px1"),
            "blueliv_parser" => Self::Blueliv,
            "parse_uscert_csv" => Self::Uscert,
            "gz_proxyrss" => Self::Proxy,
            "hostname_resolve" | "hostname_resolver" | "hphosts2ips" => Self::Hostname(
                arg(step, "threads")
                    .parse::<usize>()
                    .ok()
                    .filter(|&n| n > 0)
                    .unwrap_or(10)
                    .min(100),
                step.name == "hphosts2ips",
            ),
            "json_path" | "json_paths" => {
                let raw = [
                    if step.name == "json_paths" {
                        arg(step, "paths")
                    } else {
                        ""
                    },
                    arg(step, "path"),
                    arg(step, "value"),
                ]
                .into_iter()
                .find(|v| !v.is_empty())
                .ok_or_else(error)?;
                let paths = if step.name == "json_paths" {
                    raw.split([',', '\n', '\r', '\t'])
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                        .collect::<Vec<_>>()
                } else {
                    vec![raw]
                };
                if paths.is_empty() {
                    return Err(error());
                }
                Self::Json(
                    paths
                        .into_iter()
                        .map(|path| {
                            let path = path.strip_prefix("$.").unwrap_or(path);
                            let path = path.strip_prefix('$').unwrap_or(path);
                            path.replace("[*]", ".*")
                                .replace(']', "")
                                .replace('[', ".#")
                                .split('.')
                                .map(str::trim)
                                .filter(|v| !v.is_empty())
                                .map(str::to_owned)
                                .collect()
                        })
                        .collect(),
                )
            }
            _ => return Ok(None),
        }))
    }
    fn xml(tag: &str, kind: &'static str) -> io::Result<Self> {
        let tag = regex::escape(tag);
        Ok(Self::Xml(
            regexp::compile(&format!("(?is)<{tag}[^>]*>(.*?)</{tag}>"))?,
            kind,
        ))
    }
    pub(super) fn run(&self, input: &[u8]) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        match self {
            Self::Hostname(workers, hosts_file) => {
                return super::hostname::resolve(input, *workers, *hosts_file)
            }
            Self::Captures(re, dedup) => {
                let mut seen = BTreeSet::new();
                let text = regexp::text(input)?;
                let mut original = regexp::Original::new(input);
                for found in re.captures_iter(&text) {
                    let group = if found.len() > 1 {
                        found.get(1)
                    } else {
                        found.get(0)
                    };
                    if let Some(group) = group {
                        let value = trim(original.capture(group.range())?);
                        if !dedup || seen.insert(value) {
                            emit(&mut out, value)?;
                        }
                    }
                }
            }
            Self::Xml(re, kind) => {
                super::Header::default().check(input)?;
                let text = regexp::text(input)?;
                let mut original = regexp::Original::new(input);
                for found in re.captures_iter(&text) {
                    let value =
                        unescape(original.capture(found.get(1).expect("XML capture").range())?);
                    let value = trim(&value);
                    match *kind {
                        "tag" => emit(&mut out, value)?,
                        "resolve" => {
                            if let Some(end) =
                                value.iter().rposition(|&b| b == b':').filter(|&n| n > 0)
                            {
                                emit(&mut out, &value[..end])?;
                            }
                        }
                        "proxy" => {
                            if std::str::from_utf8(value)
                                .ok()
                                .and_then(|v| v.parse::<IpAddr>().ok())
                                .is_some()
                            {
                                emit(&mut out, value)?;
                            }
                        }
                        "title" => {
                            let value = value.split(|&b| b == b'|').next().unwrap_or_default();
                            let filter = super::lines::Filter::new(&ProcessorStep {
                                name: "extract_ipv4".into(),
                                args: Default::default(),
                            })?;
                            let extracted = filter.apply(value)?;
                            if let Some(first) = extracted.split(|&b| b == b'\n').next() {
                                emit(&mut out, first)?;
                            }
                        }
                        "dshield" => {
                            let parts = value
                                .split(|&b| b == b'.')
                                .map(|v| {
                                    std::str::from_utf8(v)
                                        .ok()
                                        .and_then(|v| v.parse::<i64>().ok())
                                })
                                .collect::<Option<Vec<_>>>();
                            if let Some(parts) = parts.filter(|v| v.len() == 4) {
                                emit(
                                    &mut out,
                                    parts
                                        .iter()
                                        .map(i64::to_string)
                                        .collect::<Vec<_>>()
                                        .join(".")
                                        .as_bytes(),
                                )?;
                            }
                        }
                        _ => unreachable!(),
                    }
                }
            }
            Self::Zip(name, split) => {
                let bytes = unzip(input, name)?;
                if *split {
                    super::Header::default().check(&bytes)?;
                    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
                    for line in bytes.split(|b| matches!(b, b',' | b'\r' | b'\n')) {
                        emit(&mut out, line)?;
                    }
                } else {
                    return Ok(bytes);
                }
            }
            Self::Csv(kind) => {
                if *kind == "px1" {
                    with_zip_member(input, "IP2PROXY-LITE-PX1.CSV", |file| {
                        // Only the archive and rendered output require materialization.
                        let mut reader = io::BufReader::new(super::Reader::raw(file));
                        csv_rows(kind, &mut reader, &mut out)
                    })?;
                } else {
                    csv_rows(kind, &mut &input[..], &mut out)?;
                }
            }
            Self::Json(paths) => {
                let value: serde_json::Value = super::json::decode(input)?;
                for path in paths {
                    lookup(&value, path, &mut out)?;
                }
            }
            Self::Blueliv => {
                let payload: Option<super::json::Payload> = super::json::decode(input)?;
                for item in payload
                    .and_then(|p| p.items)
                    .unwrap_or_default()
                    .into_iter()
                    .flatten()
                {
                    if let Some(value) = item.ip {
                        if !value.trim().eq_ignore_ascii_case("null") {
                            emit(&mut out, value.as_bytes())?;
                        }
                    }
                }
            }
            Self::Uscert | Self::Proxy => {
                super::Header::default().check(input)?;
                let input = input.strip_prefix(b"\xef\xbb\xbf").unwrap_or(input);
                for line in input.split(|b| matches!(b, b'\r' | b'\n')) {
                    if matches!(self, Self::Uscert) {
                        if line
                            .windows(b"IP Watchlist".len())
                            .any(|w| w == b"IP Watchlist")
                        {
                            let value = trim(line.split(|&b| b == b',').next().unwrap_or_default());
                            let value = value.trim_ascii();
                            let start =
                                value.iter().position(|&b| b != b'"').unwrap_or(value.len());
                            let end = value
                                .iter()
                                .rposition(|&b| b != b'"')
                                .map_or(start, |n| n + 1);
                            emit(&mut out, &value[start..end])?;
                        }
                    } else {
                        let line = super::lines::normalized(line, Some(b'#'));
                        if let Some(end) = line.iter().position(|&b| b == b':') {
                            emit(&mut out, &line[..end])?;
                        }
                    }
                }
            }
        }
        Ok(out)
    }
}
fn csv_rows(kind: &str, reader: &mut impl io::BufRead, out: &mut Vec<u8>) -> io::Result<()> {
    let mut header = super::Header::default();
    while let Some(row) = csv::record(reader, false, false, &mut header)? {
        match kind {
            "cta" => {
                if let Some(value) = row.get(2) {
                    emit(out, value)?;
                }
            }
            "phishing" => {
                if let Some(value) = row.get(9) {
                    let value = value
                        .iter()
                        .map(|&b| if b == b'|' { b'_' } else { b })
                        .collect::<Vec<_>>();
                    emit(out, &value)?;
                }
            }
            "client9" if row.len() >= 2 => {
                let a = trim(&row[0]);
                let b = trim(&row[1]);
                if !a.is_empty() && !b.is_empty() {
                    let mut value = a.to_vec();
                    value.push(b'-');
                    value.extend_from_slice(b);
                    emit(out, &value)?;
                }
            }
            "px1" if row.len() >= 2 => {
                let number = |value: &[u8]| {
                    std::str::from_utf8(trim(value))
                        .ok()
                        .map(|v| v.trim_matches('"'))
                        .filter(|v| v.bytes().all(|b| b.is_ascii_digit()))
                        .and_then(|v| v.parse::<u32>().ok())
                };
                if let (Some(a), Some(b)) = (number(&row[0]), number(&row[1])) {
                    let a = Ipv4Addr::from(a);
                    let b = Ipv4Addr::from(b);
                    emit(
                        out,
                        if a == b {
                            a.to_string()
                        } else {
                            format!("{a}-{b}")
                        }
                        .as_bytes(),
                    )?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn unzip(input: &[u8], name: &str) -> io::Result<Vec<u8>> {
    with_zip_member(input, name, |mut file| read_bounded(&mut file))
}

fn with_zip_member<T>(
    input: &[u8],
    name: &str,
    consume: impl FnOnce(&mut dyn Read) -> io::Result<T>,
) -> io::Result<T> {
    let mut archive = zip::ZipArchive::new(Cursor::new(input)).map_err(|_| input_error())?;
    for index in 0..archive.len() {
        let mut file = archive.by_index(index).map_err(|_| input_error())?;
        if file.is_dir() || (!name.is_empty() && file.name_raw() != name.as_bytes()) {
            continue;
        }
        return consume(&mut file).map_err(|e| {
            if super::input_failure(&e).is_some() {
                e
            } else {
                input_error()
            }
        });
    }
    Err(input_error())
}
fn unescape(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut rest = input;
    while !rest.is_empty() {
        let replacement = [
            (b"&lt;".as_slice(), b'<'),
            (b"&gt;", b'>'),
            (b"&amp;", b'&'),
            (b"&quot;", b'"'),
            (b"&#39;", b'\''),
        ]
        .into_iter()
        .find(|(key, _)| rest.starts_with(key));
        if let Some((key, value)) = replacement {
            out.push(value);
            rest = &rest[key.len()..];
        } else {
            out.push(rest[0]);
            rest = &rest[1..];
        }
    }
    out
}
fn lookup(value: &serde_json::Value, path: &[String], out: &mut Vec<u8>) -> io::Result<()> {
    use serde_json::Value;
    let Some((part, rest)) = path.split_first() else {
        return match value {
            Value::Null => Ok(()),
            Value::String(s) => emit(out, s.as_bytes()),
            Value::Number(n) => emit(
                out,
                n.as_f64().ok_or_else(input_error)?.to_string().as_bytes(),
            ),
            _ => {
                let mut bytes = Vec::new();
                encode_json(value, &mut bytes)?;
                emit(out, &bytes)
            }
        };
    };
    match value {
        Value::Object(map) => {
            if part == "*" {
                for value in map.values() {
                    lookup(value, rest, out)?;
                }
            } else if let Some(value) = map.get(part) {
                lookup(value, rest, out)?;
            }
        }
        Value::Array(values) => {
            if part == "*" {
                for value in values {
                    lookup(value, rest, out)?;
                }
            } else {
                let index = part
                    .strip_prefix('#')
                    .ok_or_else(input_error)?
                    .parse::<usize>();
                if let Ok(index) = index {
                    if let Some(value) = values.get(index) {
                        lookup(value, rest, out)?;
                    }
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn encode_json(value: &serde_json::Value, out: &mut Vec<u8>) -> io::Result<()> {
    use serde_json::Value;
    let put = |out: &mut Vec<u8>, bytes: &[u8]| -> io::Result<()> {
        if out.len().saturating_add(bytes.len()) > MATERIALIZE_LIMIT {
            return Err(input_error());
        }
        out.extend_from_slice(bytes);
        Ok(())
    };
    match value {
        Value::Null => put(out, b"null")?,
        Value::Bool(v) => put(out, if *v { b"true" } else { b"false" })?,
        Value::Number(n) => {
            let n = n
                .as_f64()
                .filter(|v| v.is_finite())
                .ok_or_else(input_error)?;
            let text = if n.abs() >= 1e21 || (n != 0.0 && n.abs() < 1e-6) {
                let text = format!("{n:e}");
                if let Some((m, e)) = text.split_once('e') {
                    let e = e.parse::<i32>().map_err(|_| input_error())?;
                    format!("{m}e{e:+}")
                } else {
                    text
                }
            } else {
                n.to_string()
            };
            put(out, text.as_bytes())?;
        }
        Value::String(s) => {
            let escaped = serde_json::to_string(s)
                .map_err(|_| input_error())?
                .replace('<', r"\u003c")
                .replace('>', r"\u003e")
                .replace('&', r"\u0026")
                .replace('\u{2028}', r"\u2028")
                .replace('\u{2029}', r"\u2029");
            put(out, escaped.as_bytes())?;
        }
        Value::Array(values) => {
            put(out, b"[")?;
            for (i, v) in values.iter().enumerate() {
                if i != 0 {
                    put(out, b",")?;
                }
                encode_json(v, out)?;
            }
            put(out, b"]")?;
        }
        Value::Object(map) => {
            put(out, b"{")?;
            for (i, (k, v)) in map.iter().enumerate() {
                if i != 0 {
                    put(out, b",")?;
                }
                encode_json(&Value::String(k.clone()), out)?;
                put(out, b":")?;
                encode_json(v, out)?;
            }
            put(out, b"}")?;
        }
    }
    Ok(())
}
