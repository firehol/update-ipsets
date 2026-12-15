//! Streaming provider formats with shared decoded-byte and record bounds.
use super::{
    records::{Label, Records},
    Family, Input, MAX_DECODED, MAX_RECORD,
};
use crate::layout::Root;
use iprange_livedb::{CancellationToken, FeedName};
use std::{
    cell::Cell,
    fs::File,
    io::{self, BufRead, BufReader, Read},
    net::IpAddr,
    path::Path,
    rc::Rc,
};
mod archives;
mod errors;
mod tar_entries;
mod zip_entries;

pub(super) struct Decoded {
    left: Rc<Cell<u64>>,
}
impl Decoded {
    pub fn new() -> Self {
        Self {
            left: Rc::new(Cell::new(MAX_DECODED)),
        }
    }
    fn reader<R: Read>(&self, input: R, token: &CancellationToken) -> Bounded<R> {
        Bounded {
            input,
            token: token.clone(),
            left: self.left.clone(),
        }
    }
}
struct Bounded<R> {
    input: R,
    token: CancellationToken,
    left: Rc<Cell<u64>>,
}
impl<R: Read> Read for Bounded<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        errors::check(&self.token)?;
        let len = out.len().min((self.left.get() + 1) as usize);
        let n = self.input.read(&mut out[..len])?;
        self.left.set(
            self.left
                .get()
                .checked_sub(n as u64)
                .ok_or_else(|| super::invalid("provider decoded-byte limit"))?,
        );
        Ok(n)
    }
}
pub(super) fn component(
    root: &mut Root,
    name: FeedName,
    config: &Input,
    path: &Path,
    records: &mut Records,
    decoded: &Decoded,
    token: &CancellationToken,
) -> io::Result<()> {
    let file = File::open(path)?;
    let result = match config.format.as_str() {
        "iptoasn_combined_tsv" | "caida_prefix2as" => {
            let input = decoded.reader(errors::gzip(file, token), token);
            text(BufReader::new(input), config, records, token)
        }
        "dbip_country_csv" => {
            let input = decoded.reader(errors::gzip(file, token), token);
            csv(BufReader::new(input), config, records)
        }
        "dbip_asn_lite_mmdb" => {
            let input = decoded.reader(errors::gzip(file, token), token);
            mmdb(root, name, input, config, records, token)
        }
        "ipdeny_country_tar_gz" | "maxmind_asn_mmdb_tar_gz" => {
            archives::tar(root, name, file, config, records, decoded, token)
        }
        "ip2location_country_zip" | "ipip_country_zip" | "maxmind_country_csv" => {
            archives::zip(file, config, records, decoded, token)
        }
        _ => Err(super::invalid("unknown provider input format")),
    };
    result.map_err(errors::restore_cancel)
}
fn mmdb(
    root: &mut Root,
    name: FeedName,
    input: impl Read,
    config: &Input,
    records: &mut Records,
    token: &CancellationToken,
) -> io::Result<()> {
    let mut remaining = MAX_DECODED;
    // Reserve the maximum decoded mapping alongside ranges until its owner closes.
    records.charge(MAX_DECODED)?;
    let result = super::mmdb::scan(
        root,
        name,
        input,
        &mut remaining,
        token,
        |family, from, to, asn, org| {
            if accepts(config.family, family) {
                let id = records.label(Label::Asn(asn, org.into()))?;
                records.emit(family, from, to, id, 0)?;
            }
            Ok(())
        },
    );
    records
        .bytes_left
        .set(records.bytes_left.get() + MAX_DECODED);
    result.map(|_| ())
}
fn accepts(expected: Family, actual: Family) -> bool {
    expected == Family::Both || expected == actual
}
fn line(input: &mut impl BufRead) -> io::Result<Option<String>> {
    let mut bytes = Vec::new();
    input
        .take(MAX_RECORD as u64 + 1)
        .read_until(b'\n', &mut bytes)?;
    if bytes.len() > MAX_RECORD {
        return Err(super::invalid("provider text record limit"));
    }
    if bytes.is_empty() {
        return Ok(None);
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| super::invalid("provider text is not UTF-8"))
}
// Rust accepts a leading '+' for unsigned integers. Go's decimal fields do not.
fn unsigned<T: std::str::FromStr>(value: &str) -> Option<T> {
    if !value.as_bytes().first()?.is_ascii_digit() {
        return None;
    }
    value.parse().ok()
}
fn ip(value: &str) -> Option<(Family, u128)> {
    match value.parse::<IpAddr>().ok()? {
        IpAddr::V4(a) => Some((Family::Ipv4, u32::from(a) as u128)),
        IpAddr::V6(a) => match a.to_ipv4_mapped() {
            Some(v) => Some((Family::Ipv4, u32::from(v) as u128)),
            None => Some((Family::Ipv6, u128::from(a))),
        },
    }
}
fn cidr(value: &str) -> Option<(Family, u128, u128, u8)> {
    let (address, prefix) = value.split_once('/')?;
    let (family, n) = ip(address)?;
    let prefix = unsigned::<u8>(prefix)?;
    let width = if family == Family::Ipv4 { 32 } else { 128 };
    if prefix > width {
        return None;
    }
    let host = if prefix == 0 {
        if width == 32 {
            u32::MAX as u128
        } else {
            u128::MAX
        }
    } else {
        (1u128 << (width - prefix)) - 1
    };
    Some((family, n & !host, n | host, prefix))
}
fn token(value: &str) -> Option<(Family, u128, u128)> {
    let value = value.trim_matches('"').trim();
    if value.contains('/') {
        return cidr(value).map(|(f, a, b, _)| (f, a, b));
    }
    if let Some((a, b)) = value.split_once('-') {
        let (f, a) = ip(a.trim().trim_matches('"'))?;
        let (g, b) = ip(b.trim().trim_matches('"'))?;
        return (f == g).then_some((f, a, b));
    }
    ip(value.trim_matches('"')).map(|(f, n)| (f, n, n))
}
fn country(value: &str) -> String {
    let value = value.trim().to_uppercase();
    let value = value.trim_matches('"');
    if matches!(value, "" | "-" | "ZZ") {
        "COUNTRYLESS".into()
    } else {
        value.trim().into()
    }
}
fn text(
    mut input: impl BufRead,
    config: &Input,
    records: &mut Records,
    cancel: &CancellationToken,
) -> io::Result<()> {
    while let Some(row) = line(&mut input)? {
        if cancel.is_cancelled() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "provider cancelled",
            ));
        }
        let row = row.trim();
        if row.is_empty() || row.starts_with('#') {
            continue;
        }
        let (f, lo, hi, asn, org, prefix) = if config.format == "caida_prefix2as" {
            let mut fields = row.split_whitespace();
            let address = fields
                .next()
                .ok_or_else(|| super::invalid("invalid CAIDA row"))?;
            let prefix = fields
                .next()
                .ok_or_else(|| super::invalid("invalid CAIDA row"))?;
            let asn = fields
                .next()
                .ok_or_else(|| super::invalid("invalid CAIDA row"))?;
            let (f, a, b, p) = cidr(&format!("{address}/{prefix}"))
                .ok_or_else(|| super::invalid("invalid CAIDA prefix"))?;
            let asn = unsigned::<u32>(asn.split(['_', ',']).next().unwrap())
                .ok_or_else(|| super::invalid("invalid CAIDA ASN"))?;
            (f, a, b, asn, "", p)
        } else {
            let mut fields = row.split('\t');
            let a = fields.next().and_then(|x| ip(x.trim()));
            let b = fields.next().and_then(|x| ip(x.trim()));
            let asn = fields.next().and_then(|x| unsigned::<u32>(x.trim()));
            let country = fields.next();
            let org = fields.next();
            let (Some((f, a)), Some((g, b)), Some(asn), Some(_), Some(org)) =
                (a, b, asn, country, org)
            else {
                return Err(super::invalid("invalid IPtoASN row"));
            };
            if f != g {
                return Err(super::invalid("mixed provider address families"));
            }
            (f, a, b, asn, org.trim(), 0)
        };
        if lo > hi {
            return Err(super::invalid("reversed provider range"));
        }
        if asn == 0 || !accepts(config.family, f) {
            records.skipped += 1;
            continue;
        }
        let label = records.label(Label::Asn(asn, org.into()))?;
        records.emit(f, lo, hi, label, prefix)?;
    }
    Ok(())
}
fn row(input: &mut impl BufRead) -> io::Result<Option<Vec<String>>> {
    crate::extract::csv::record_bounded(input, false, false, MAX_RECORD)?
        .map(|row| {
            row.into_iter()
                .map(|f| {
                    String::from_utf8(f).map_err(|_| super::invalid("provider CSV is not UTF-8"))
                })
                .collect()
        })
        .transpose()
}
fn csv(mut input: impl BufRead, config: &Input, records: &mut Records) -> io::Result<()> {
    while let Some(row) = row(&mut input)? {
        let numeric = config.format == "ip2location_country_zip";
        if row.len() < if numeric { 4 } else { 3 } {
            records.skipped += 1;
            continue;
        }
        let endpoints = if numeric {
            let family = config.family;
            if family == Family::Both {
                return Err(super::invalid(
                    "numeric country input requires explicit family",
                ));
            }
            let a = unsigned::<u128>(row[0].trim().trim_matches('"'));
            let b = unsigned::<u128>(row[1].trim().trim_matches('"'));
            a.zip(b)
                .filter(|(a, b)| {
                    family == Family::Ipv6 || (*a <= u32::MAX as u128 && *b <= u32::MAX as u128)
                })
                .map(|(a, b)| (family, a, b))
        } else {
            ip(row[0].trim().trim_matches('"'))
                .zip(ip(row[1].trim().trim_matches('"')))
                .and_then(|((f, a), (g, b))| (f == g).then_some((f, a, b)))
        };
        let Some((family, a, b)) = endpoints else {
            records.skipped += 1;
            continue;
        };
        if !accepts(config.family, family) {
            records.skipped += 1;
            continue;
        }
        let id = records.label(Label::Country(country(&row[2])))?;
        records.emit(family, a, b, id, 0)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
