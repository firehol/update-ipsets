use crate::catalog::ProcessorStep;
use regex::bytes::Regex;
use std::{io, net::IpAddr, sync::OnceLock};

pub(super) enum Filter {
    Comments(Option<u8>),
    Dshield,
    Tor,
    Dataplane,
    Remove(&'static [u8]),
    Append(&'static [u8]),
    Cut(Vec<u8>, usize),
    Grep(Regex, bool),
    Extract(Regex),
    Subnet,
    P2p(Regex, bool),
    Ip(&'static str),
    Snort,
    Pix,
}
fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}
fn regex(pattern: &str) -> io::Result<Regex> {
    Regex::new(pattern).map_err(|_| invalid("invalid processor regex"))
}
fn argument<'a>(step: &'a ProcessorStep, key: &str) -> &'a str {
    step.args.get(key).map(String::as_str).unwrap_or("")
}
pub(super) fn index(step: &ProcessorStep, key: &str) -> io::Result<usize> {
    let raw = argument(step, key).trim();
    if raw.is_empty() {
        return Ok(0);
    }
    raw.parse::<isize>()
        .ok()
        .and_then(|n| n.checked_sub(1))
        .and_then(|n| usize::try_from(n).ok())
        .ok_or_else(|| invalid("invalid processor field index"))
}
pub(super) fn trim(bytes: &[u8]) -> &[u8] {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^\s+|\s+$").unwrap());
    let start = re
        .find(bytes)
        .filter(|m| m.start() == 0)
        .map_or(0, |m| m.end());
    let bytes = &bytes[start..];
    let end = re.find(bytes).map_or(bytes.len(), |m| m.start());
    &bytes[..end]
}
pub(super) fn fields(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\s+").unwrap())
        .split(bytes)
        .filter(|v| !v.is_empty())
}
pub(super) fn normalized(bytes: &[u8], marker: Option<u8>) -> Vec<u8> {
    let bytes = marker
        .and_then(|m| bytes.iter().position(|&b| b == m))
        .map_or(bytes, |n| &bytes[..n]);
    let mut result = Vec::new();
    for field in fields(bytes) {
        if !result.is_empty() {
            result.push(b' ');
        }
        result.extend_from_slice(field);
    }
    result
}
fn append(out: &mut Vec<u8>, value: &[u8]) -> io::Result<()> {
    if value.is_empty() {
        return Ok(());
    }
    if out.len().saturating_add(value.len()).saturating_add(1) > super::MATERIALIZE_LIMIT {
        return Err(super::invalid_body(
            "processor output record exceeds materialization limit",
        ));
    }
    out.extend_from_slice(value);
    out.push(b'\n');
    Ok(())
}
impl Filter {
    pub(super) fn new(step: &ProcessorStep) -> io::Result<Self> {
        let octet = r"(?:25[0-5]|2[0-4][0-9]|1[0-9][0-9]|[1-9]?[0-9])";
        let ip = format!(r"{octet}(?:\.{octet}){{3}}");
        Ok(match step.name.as_str() {
            "remove_comments" => Self::Comments(Some(b'#')),
            "remove_comments_semi" | "remove_comments_semi_colon" => Self::Comments(Some(b';')),
            "trim" => Self::Comments(None),
            "dshield_format" | "dshield_parser" => Self::Dshield,
            "torproject_exits" => Self::Tor,
            "dataplane_column3" => Self::Dataplane,
            "remove_slash32" => Self::Remove(b"/32"),
            "remove_slash128" => Self::Remove(b"/128"),
            "append_slash32" => Self::Append(b"/32"),
            "append_slash128" => Self::Append(b"/128"),
            "cut_delimiter" => {
                let mut delimiter = argument(step, "delimiter");
                if delimiter.is_empty() {
                    delimiter = argument(step, "value");
                }
                if delimiter.is_empty() {
                    delimiter = " ";
                }
                Self::Cut(delimiter.as_bytes().to_vec(), index(step, "field")?)
            }
            "grep" | "grep_not" => {
                let mut pattern = argument(step, "pattern").trim();
                if pattern.is_empty() {
                    pattern = argument(step, "value").trim();
                }
                if pattern.is_empty() {
                    return Err(invalid("missing grep pattern"));
                }
                let mut pattern = if !argument(step, "literal").is_empty() {
                    regex::escape(pattern)
                } else {
                    pattern.to_owned()
                };
                if !argument(step, "case_insensitive").is_empty() {
                    pattern = format!("(?i){pattern}");
                }
                Self::Grep(super::regexp::compile(&pattern)?, step.name == "grep_not")
            }
            "extract_ipv4" | "extract_ipv4_from_any_file" => {
                Self::Extract(regex(&format!(r"(?-u:(?:^|[^0-9.])({ip})(?:$|[^0-9.]))"))?)
            }
            "extract_ipv4_cidr" | "extract_cidr" | "extract_ipv4_cidr_from_any_file" => {
                Self::Extract(regex(&format!(
                    r"(?-u:(?:^|[^0-9./])({ip}(?:/(?:3[0-2]|[12]?[0-9]))?)(?:$|[^0-9./]))"
                ))?)
            }
            "subnet_to_cidr" | "subnet_to_bitmask" => Self::Subnet,
            "p2p_blocklist" | "p2p_gz" | "p2p_blocklist_ips" | "p2p_gz_ips" => {
                Self::P2p(regex(&format!("^({ip}-{ip})$"))?, false)
            }
            "p2p_blocklist_proxy" | "p2p_gz_proxy" => {
                Self::P2p(regex(&format!("^({ip}-{ip})$"))?, true)
            }
            "filter_ip4" => Self::Ip("ip4"),
            "filter_net4" => Self::Ip("net4"),
            "filter_all4" => Self::Ip("all4"),
            "filter_invalid4" => Self::Ip("invalid4"),
            "filter_ip6" => Self::Ip("ip6"),
            "filter_net6" => Self::Ip("net6"),
            "filter_all6" => Self::Ip("all6"),
            "snort_rules" | "snort_alert_rules_to_ipv4" => Self::Snort,
            "pix_deny_rules" | "pix_deny_rules_to_ipv4" => Self::Pix,
            _ => return Err(invalid("unsupported processor")),
        })
    }
    pub(super) fn apply(&self, line: &[u8]) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        match self {
            Self::Comments(marker) => append(&mut out, &normalized(line, *marker))?,
            Self::Dshield => {
                let text = normalized(line, Some(b'#'));
                let fields = fields(&text).take(3).collect::<Vec<_>>();
                if fields.len() >= 3 && fields[0].first().is_some_and(|b| (b'1'..=b'9').contains(b))
                {
                    let mut value = fields[0].to_vec();
                    value.push(b'/');
                    value.extend_from_slice(fields[2]);
                    append(&mut out, &value)?;
                }
            }
            Self::Tor => {
                let mut f = fields(line);
                if f.next() == Some(b"ExitAddress".as_slice()) {
                    append(&mut out, f.next().unwrap_or_default())?;
                }
            }
            Self::Dataplane => {
                let text = normalized(line, Some(b'#'));
                if let Some(value) = text.split(|&b| b == b'|').nth(2) {
                    append(&mut out, &normalized(value, None))?;
                }
            }
            Self::Remove(suffix) => {
                let value = trim(line);
                append(&mut out, value.strip_suffix(*suffix).unwrap_or(value))?;
            }
            Self::Append(suffix) => {
                if let Some(value) = fields(line).next() {
                    let mut value = value.to_vec();
                    if !value.contains(&b'/') {
                        value.extend_from_slice(suffix);
                    }
                    append(&mut out, &value)?;
                }
            }
            Self::Cut(delimiter, index) => {
                let mut rest = line;
                let mut selected = Some(rest);
                for _ in 0..*index {
                    selected = rest
                        .windows(delimiter.len())
                        .position(|w| w == delimiter)
                        .map(|pos| &rest[pos + delimiter.len()..]);
                    match selected {
                        Some(next) => rest = next,
                        None => break,
                    }
                }
                if let Some(value) = selected {
                    let end = value
                        .windows(delimiter.len())
                        .position(|w| w == delimiter)
                        .unwrap_or(value.len());
                    append(&mut out, trim(&value[..end]))?;
                }
            }
            Self::Grep(re, invert) => {
                if !line.is_empty() && re.is_match(&super::regexp::text(line)?) != *invert {
                    append(&mut out, line)?;
                }
            }
            Self::Extract(re) => {
                for found in re.captures_iter(line) {
                    append(&mut out, &found[1])?;
                }
            }
            Self::Subnet => {
                let value = trim(line);
                let parts = value.splitn(3, |&b| b == b'/').collect::<Vec<_>>();
                let mask = if parts.len() == 2 {
                    std::str::from_utf8(trim(parts[1])).ok().and_then(|v| {
                        v.parse::<IpAddr>().ok().and_then(|a| match a {
                            IpAddr::V4(a) => Some(a),
                            IpAddr::V6(a) => a.to_ipv4_mapped(),
                        })
                    })
                } else {
                    None
                };
                if let Some(mask) = mask
                    .map(u32::from)
                    .filter(|m| m.leading_ones() + m.trailing_zeros() == 32)
                {
                    let mut value = trim(parts[0]).to_vec();
                    value.extend_from_slice(format!("/{}", mask.leading_ones()).as_bytes());
                    append(&mut out, &value)?;
                } else {
                    append(&mut out, value)?;
                }
            }
            Self::P2p(re, proxy) => {
                let value = trim(line);
                if !proxy || value.starts_with(b"Proxy") {
                    if let Some(value) = value.split(|&b| b == b':').nth(1) {
                        let value = trim(value);
                        if re.is_match(value) {
                            append(&mut out, value)?;
                        }
                    }
                }
            }
            Self::Ip(kind) => {
                let value = trim(line);
                let value = match *kind {
                    "ip4" | "net4" => value.strip_suffix(b"/32").unwrap_or(value),
                    "ip6" | "net6" => value.strip_suffix(b"/128").unwrap_or(value),
                    _ => value,
                };
                if ip_filter(value, kind) {
                    append(&mut out, value)?;
                }
            }
            Self::Snort => {
                let value = normalized(line, Some(b'#'));
                if value.starts_with(b"alert ") {
                    if let Some(start) = value.iter().position(|&b| b == b'[') {
                        if let Some(end) = value
                            .iter()
                            .position(|&b| b == b']')
                            .filter(|&end| end > start)
                        {
                            for part in value[start + 1..end].split(|&b| b == b',') {
                                append(&mut out, trim(part))?;
                            }
                        }
                    }
                }
            }
            Self::Pix => {
                let value = normalized(line, Some(b'#'));
                if fields(&value).take(7).count() >= 7 && value.starts_with(b"access-list ") {
                    let host = b" deny ip host ";
                    let generic = b" deny ip ";
                    if let Some(i) = value.windows(host.len()).position(|w| w == host) {
                        if let Some(host) = fields(&value[i + host.len()..]).next() {
                            append(&mut out, host)?;
                        }
                    } else if let Some(i) = value.windows(generic.len()).position(|w| w == generic)
                    {
                        let mut f = fields(&value[i + generic.len()..]);
                        if let (Some(a), Some(b)) = (f.next(), f.next()) {
                            let mut result = a.to_vec();
                            result.push(b'/');
                            result.extend_from_slice(b);
                            append(&mut out, &result)?;
                        }
                    }
                }
            }
        }
        Ok(out)
    }
}
fn is_v4(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(_) => true,
        IpAddr::V6(v) => v.to_ipv4_mapped().is_some(),
    }
}
fn ip_filter(value: &[u8], kind: &str) -> bool {
    if value.is_empty() {
        return false;
    }
    if kind == "invalid4" {
        return value != b"0.0.0.0" && !value.ends_with(b"/0");
    }
    let Ok(text) = std::str::from_utf8(value) else {
        return false;
    };
    let ip = text.parse::<IpAddr>().ok();
    let cidr = text.split_once('/').and_then(|(a, p)| {
        let a = a.parse::<IpAddr>().ok()?;
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let p = p.parse::<u32>().ok()?;
        (p <= if a.is_ipv4() { 32 } else { 128 }).then_some((a, p))
    });
    match kind {
        "ip4" => ip.is_some_and(is_v4),
        "ip6" => ip.is_some_and(|a| !is_v4(a)),
        "all4" => ip.is_some_and(is_v4) || cidr.is_some_and(|(a, _)| is_v4(a)),
        "all6" => ip.is_some_and(|a| !is_v4(a)) || cidr.is_some_and(|(a, _)| !is_v4(a)),
        "net4" => cidr.is_some() && !value.ends_with(b"/0") && !value.ends_with(b"/32"),
        "net6" => cidr.is_some_and(|(a, p)| match a {
            IpAddr::V4(_) => false,
            IpAddr::V6(a) => {
                let mask = if p == 0 { 0 } else { u128::MAX << (128 - p) };
                !is_v4(IpAddr::V6((u128::from(a) & mask).into()))
            }
        }),
        _ => false,
    }
}
