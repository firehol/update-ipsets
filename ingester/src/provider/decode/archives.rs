use super::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

pub(super) fn tar(
    root: &mut Root,
    name: FeedName,
    file: File,
    config: &Input,
    records: &mut Records,
    decoded: &Decoded,
    cancel: &CancellationToken,
) -> io::Result<()> {
    let input = decoded.reader(super::errors::gzip(file, cancel), cancel);
    let mut selected = false;
    // At most a GNU name, the previous PAX path, one raw record and its replacement.
    const HEADERS: usize = 4 * MAX_RECORD;
    records.dictionary_charge(HEADERS)?;
    let result = super::tar_entries::walk(input, decoded, |path, regular, mut entry| {
        if regular {
            if config.format == "maxmind_asn_mmdb_tar_gz" && !selected && path.ends_with(b".mmdb") {
                mmdb(root, name, &mut entry, config, records, cancel)?;
                selected = true;
            } else if config.format == "ipdeny_country_tar_gz" && path.ends_with(b".zone") {
                let base = path.rsplit(|&b| b == b'/').next().unwrap();
                let code =
                    String::from_utf8_lossy(base.strip_suffix(b".zone").unwrap()).to_uppercase();
                let id = records.label(Label::Country(code))?;
                for family in [Family::Ipv4, Family::Ipv6] {
                    if accepts(config.family, family) {
                        records.replace(id, family)?;
                    }
                }
                zones(
                    BufReader::new(&mut entry),
                    config.family,
                    id,
                    records,
                    cancel,
                )?;
                selected = true;
            }
        }
        Ok(())
    });
    records.dictionary_release(HEADERS);
    result?;
    if !selected && config.format == "maxmind_asn_mmdb_tar_gz" {
        return Err(super::super::invalid(
            "provider archive has no required member",
        ));
    }
    Ok(())
}
pub(super) fn zip(
    file: File,
    config: &Input,
    records: &mut Records,
    decoded: &Decoded,
    cancel: &CancellationToken,
) -> io::Result<()> {
    let mut directory = super::zip_entries::Directory::open(file, cancel)?;
    let mut selected = Vec::new();
    let desired = match config.format.as_str() {
        "ipip_country_zip" => vec!["country.txt"],
        "ip2location_country_zip" => vec![if config.family == Family::Ipv6 {
            "IP2LOCATION-LITE-DB1.IPV6.CSV"
        } else {
            "IP2LOCATION-LITE-DB1.CSV"
        }],
        _ => {
            let mut names = vec!["GeoLite2-Country-Locations-en.csv"];
            if config.family != Family::Ipv6 {
                names.push("GeoLite2-Country-Blocks-IPv4.csv")
            };
            if config.family != Family::Ipv4 {
                names.push("GeoLite2-Country-Blocks-IPv6.csv")
            };
            names
        }
    };
    for suffix in desired {
        let mut found = None;
        let mut offset = directory.start();
        for _ in 0..directory.count() {
            let entry = directory.entry(offset)?;
            let matches = if config.format == "maxmind_country_csv" {
                entry.name.ends_with(suffix.as_bytes())
            } else {
                entry.name.rsplit(|&b| b == b'/').find(|s| !s.is_empty()) == Some(suffix.as_bytes())
            };
            if matches {
                found = Some(offset);
                break;
            }
            offset = entry.next;
        }
        selected.push(
            found.ok_or_else(|| super::super::invalid("provider ZIP required member missing"))?,
        );
    }
    let mut locations = BTreeMap::<String, BTreeSet<String>>::new();
    let mut dictionary_bytes = 0usize;
    for (position, &index) in selected.iter().enumerate() {
        let header = directory.entry(index)?;
        let size = header.size;
        let before = decoded.left.get();
        let mut archive = directory.archive(header)?;
        let entry = archive.by_index(0).map_err(super::errors::zip)?;
        let mut input = BufReader::new(decoded.reader(super::errors::Parsed(entry), cancel));
        if config.format == "ip2location_country_zip" {
            csv(&mut input, config, records)?
        } else if config.format == "ipip_country_zip" {
            while let Some(line) = line(&mut input)? {
                let line = line.replace('\r', "");
                let mut fields = line.split_whitespace();
                let Some(first) = fields.next() else { continue };
                let Some(code) = fields.last() else {
                    records.skipped += 1;
                    continue;
                };
                let id = records.label(Label::Country(country(code)))?;
                match token(first) {
                    Some((f, a, b)) if accepts(config.family, f) => records.emit(f, a, b, id, 0)?,
                    _ => records.skipped += 1,
                }
            }
        } else {
            let _ = row(&mut input)?;
            while let Some(row) = row(&mut input)? {
                if cancel.is_cancelled() {
                    return Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "provider cancelled",
                    ));
                }
                if row.len() < 6 {
                    records.skipped += 1;
                    continue;
                }
                if position == 0 {
                    let id = row[0].trim().to_owned();
                    let code = country(&row[4]);
                    if locations
                        .get(&id)
                        .is_some_and(|labels| labels.contains(&code))
                    {
                        continue;
                    }
                    let charge = 4 * (id.len() + code.len()) + 512;
                    records.dictionary_charge(charge)?;
                    dictionary_bytes += charge;
                    locations.entry(id).or_default().insert(code);
                } else {
                    let member_family = if config.family == Family::Ipv6
                        || (config.family == Family::Both && position == 2)
                    {
                        Family::Ipv6
                    } else {
                        Family::Ipv4
                    };
                    let range = token(row[0].trim()).filter(|(f, _, _)| *f == member_family);
                    for id in &row[1..4] {
                        if id.trim().is_empty() {
                            continue;
                        }
                        // Go builds each referenced ID's range set before joining locations.
                        if range.is_some_and(|(_, lo, hi)| lo > hi) {
                            return Err(super::super::invalid("reversed provider range"));
                        }
                        if let Some(labels) = locations.get(id.trim()) {
                            for label in labels {
                                errors::check(cancel)?;
                                emit_geo(label, range, config, records)?;
                            }
                        }
                    }
                    if row[4].trim() == "1" {
                        emit_geo("ANONYMOUS", range, config, records)?;
                    }
                    if row[5].trim() == "1" {
                        emit_geo("SATELLITE", range, config, records)?;
                    }
                    if range.is_none() {
                        records.skipped += 1;
                    }
                }
            }
        }
        io::copy(&mut input, &mut io::sink())?;
        check_size(before, decoded, size)?;
    }
    drop(locations);
    records.dictionary_release(dictionary_bytes);
    let mut offset = directory.start();
    while offset < directory.end() {
        let header = directory.entry(offset)?;
        let next = header.next;
        if !selected.contains(&offset) {
            let size = header.size;
            let before = decoded.left.get();
            let mut archive = directory.archive(header)?;
            let entry = archive.by_index(0).map_err(super::errors::zip)?;
            io::copy(
                &mut decoded.reader(super::errors::Parsed(entry), cancel),
                &mut io::sink(),
            )?;
            check_size(before, decoded, size)?;
        }
        offset = next;
    }
    Ok(())
}
fn check_size(before: u64, decoded: &Decoded, expected: u64) -> io::Result<()> {
    if before - decoded.left.get() != expected {
        return Err(super::super::invalid("invalid provider ZIP member size"));
    }
    Ok(())
}
fn emit_geo(
    label: &str,
    range: Option<(Family, u128, u128)>,
    config: &Input,
    records: &mut Records,
) -> io::Result<()> {
    let id = records.label(Label::Country(label.into()))?;
    if let Some((f, a, b)) = range.filter(|(f, _, _)| accepts(config.family, *f)) {
        records.emit(f, a, b, id, 0)?;
    }
    Ok(())
}
struct Quiet;
impl iprange_text::DiagnosticSink for Quiet {
    fn line(&self, _: &str) {}
}
// Go falls back to ParseUint(base 0) for non-decimal address parts.
// Preserve its binary, octal and separator syntax without changing the C parser.
fn zone_ipv4(addr: &str) -> Option<u32> {
    if let Ok(ip) = addr.parse::<std::net::Ipv4Addr>() {
        return Some(ip.into());
    }
    let mut parts = addr.split('.').peekable();
    let mut shift = 32;
    let mut result = 0;
    while let Some(part) = parts.next() {
        let (base, digits) = match part.as_bytes() {
            [b'0', b'x' | b'X', ..] => (16, &part[2..]),
            [b'0', b'o' | b'O', ..] => (8, &part[2..]),
            [b'0', b'b' | b'B', ..] => (2, &part[2..]),
            [b'0', _, ..] => (8, &part[1..]),
            _ => (10, part),
        };
        let mut previous_digit = base != 10;
        let mut value = 0u32;
        for c in digits.chars() {
            if c == '_' && previous_digit {
                previous_digit = false;
                continue;
            }
            value = value.checked_mul(base)?.checked_add(c.to_digit(base)?)?;
            previous_digit = true;
        }
        if digits.is_empty() || !previous_digit || shift == 0 {
            return None;
        }
        if parts.peek().is_none() {
            return (shift == 32 || value < (1u32 << shift)).then_some(result | value);
        }
        if value > 255 {
            return None;
        }
        shift -= 8;
        result |= value << shift;
    }
    None
}

fn zone_endpoint(v: &str, family: Family) -> Option<(u128, u128)> {
    let v = v.trim();
    let (addr, prefix) = v
        .split_once('/')
        .map_or((v, None), |(a, p)| (a.trim(), Some(p.trim())));
    if family == Family::Ipv4 {
        let ip = zone_ipv4(addr)?;
        let bits = match prefix {
            None => 32,
            Some(p)
                if p.strip_prefix('+')
                    .unwrap_or(p)
                    .bytes()
                    .all(|c| c.is_ascii_digit()) =>
            {
                p.parse::<u32>().ok()?
            }
            Some(p) => {
                let mask = zone_ipv4(p)?;
                if mask.leading_ones() + mask.trailing_zeros() != 32 {
                    return None;
                }
                mask.leading_ones()
            }
        };
        let hosts = u32::MAX.checked_shr(bits).unwrap_or(0);
        return (bits <= 32).then_some(((ip & !hosts) as u128, (ip | hosts) as u128));
    }
    let ip = u128::from(addr.parse::<std::net::Ipv6Addr>().ok()?);
    let bits = prefix.unwrap_or("128").parse::<u32>().ok()?;
    let hosts = u128::MAX.checked_shr(bits).unwrap_or(0);
    (bits <= 128).then_some((ip & !hosts, ip | hosts))
}

pub(super) fn zones(
    mut input: impl BufRead,
    family: Family,
    id: u32,
    records: &mut Records,
    cancel: &CancellationToken,
) -> io::Result<()> {
    let mut resolvers = [
        (Family::Ipv4, iprange_text::Family::V4),
        (Family::Ipv6, iprange_text::Family::V6),
    ]
    .into_iter()
    .filter(|(f, _)| accepts(family, *f))
    .map(|(f, kind)| {
        (
            f,
            iprange_text::dns::Resolver::new(5, true, false, kind, false, Arc::new(Quiet)),
        )
    })
    .collect::<Vec<_>>();
    let mut first = true;
    while let Some(line) = line(&mut input)? {
        if cancel.is_cancelled() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "provider cancelled",
            ));
        }
        let line = if first {
            first = false;
            line.trim_start_matches('\u{feff}')
        } else {
            &line
        };
        let line = line.replace('\r', "");
        let line = line.split(['#', ';']).next().unwrap().trim();
        if line.is_empty() {
            continue;
        }
        let family = match family {
            Family::Both if line.contains(':') => Family::Ipv6,
            Family::Both => Family::Ipv4,
            f => f,
        };
        let endpoint = |v: &str| zone_endpoint(v, family);
        let pair = line
            .split_once('-')
            .filter(|(a, b)| !a.trim().is_empty() && !b.trim().is_empty());
        let range = if let Some((a, b)) = pair {
            endpoint(a).zip(endpoint(b)).map(|((a, _), (_, b))| (a, b))
        } else {
            endpoint(line)
        };
        if let Some((a, b)) = range {
            records.emit(family, a, b, id, 0)?
        } else if pair.is_none()
            && !(family == Family::Ipv6 && zone_ipv4(line).is_some())
            && !line.contains([' ', '/'])
            && line.contains('.')
            && line
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
        {
            for (family, dns) in &mut resolvers {
                errors::check(cancel)?;
                if dns.request(line).is_err() {
                    records.skipped += 1;
                }
                for reply in dns.drain() {
                    match reply.result {
                        Ok(ips) => {
                            for ip in ips {
                                records.emit(*family, ip, ip, id, 0)?;
                            }
                        }
                        Err(_) => records.skipped += 1,
                    }
                }
            }
        } else {
            records.skipped += 1
        }
    }
    for (_, mut dns) in resolvers {
        let _ = dns.finish();
    }
    Ok(())
}
