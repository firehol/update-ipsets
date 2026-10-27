use iprange_livedb::{AddressRange, Ipv4Key, RangeSource};
use std::{
    io::{self, BufRead},
    net::Ipv4Addr,
};

const RECORD_LIMIT: usize = 2 * 1024 * 1024;
pub(super) struct Buildzone<R> {
    reader: R,
    parts: Vec<String>,
    selected: bool,
    exclude: bool,
    record: Vec<u8>,
    batch: Vec<AddressRange<Ipv4Key>>,
    pub warnings: u64,
}
impl<R: BufRead> Buildzone<R> {
    pub fn new(reader: R, parts: &[String], exclude: bool) -> Self {
        Self {
            reader,
            parts: parts.to_vec(),
            selected: true,
            exclude,
            record: Vec::new(),
            batch: Vec::with_capacity(256),
            warnings: 0,
        }
    }
    fn next_range(&mut self) -> io::Result<Option<AddressRange<Ipv4Key>>> {
        loop {
            self.record.clear();
            loop {
                let bytes = self.reader.fill_buf()?;
                if bytes.is_empty() {
                    break;
                }
                let n = bytes
                    .iter()
                    .position(|&b| b == b'\n')
                    .map_or(bytes.len(), |n| n + 1);
                let end = bytes[n - 1] == b'\n';
                if self.record.len() + n > RECORD_LIMIT
                    || (!end && self.record.len() + n == RECORD_LIMIT)
                {
                    return Err(io::Error::other("buildzone record exceeds scanner limit"));
                }
                self.record.extend_from_slice(&bytes[..n]);
                self.reader.consume(n);
                if end {
                    break;
                }
            }
            if self.record.is_empty() {
                return Ok(None);
            }
            let text = String::from_utf8_lossy(&self.record);
            let line = text.trim();
            if line.is_empty() || line.starts_with("127.") {
                continue;
            }
            if line.starts_with("$DATASET ") {
                if let Some(name) = line.split_whitespace().nth(2) {
                    self.selected = name == "global" || self.parts.iter().any(|p| p == name);
                }
                continue;
            }
            if line.starts_with(['$', '@']) {
                continue;
            }
            if let Some(class) = line.strip_prefix(':') {
                let name = class_name(class.split(':').next().unwrap_or_default());
                self.selected = self.parts.iter().any(|p| p == name);
                continue;
            }
            let exclude = line.starts_with('!');
            let token_line = if exclude { line[1..].trim() } else { line };
            let mut fields = token_line.split_whitespace();
            let Some(token) = fields.next() else {
                continue;
            };
            let allowed = token
                .bytes()
                .all(|b| b.is_ascii_digit() || b == b'.' || b == b'/');
            if allowed && fields.next().is_some_and(|f| f.starts_with(':')) {
                continue;
            }
            let range = allowed.then(|| parse_token(token)).flatten();
            let Some(range) = range else {
                self.warnings += 1;
                continue;
            };
            if self.selected && exclude == self.exclude {
                return Ok(Some(range));
            }
        }
    }
}
impl<R: BufRead> RangeSource<AddressRange<Ipv4Key>> for Buildzone<R> {
    fn next_batch(&mut self) -> iprange_livedb::Result<Option<&[AddressRange<Ipv4Key>]>> {
        self.batch.clear();
        while self.batch.len() < 256 {
            match self.next_range().map_err(iprange_livedb::Error::Io)? {
                Some(range) => self.batch.push(range),
                None => break,
            }
        }
        Ok((!self.batch.is_empty()).then_some(&self.batch))
    }
}
fn parse_token(token: &str) -> Option<AddressRange<Ipv4Key>> {
    let (ip, prefix) = token.split_once('/').unwrap_or((token, "32"));
    let ip = u32::from(ip.parse::<Ipv4Addr>().ok()?);
    let prefix = prefix.parse::<u32>().ok()?;
    if prefix > 32 {
        return None;
    }
    let mask = u32::MAX.checked_shl(32 - prefix).unwrap_or(0);
    Some(AddressRange {
        from: Ipv4Key(ip & mask),
        to: Ipv4Key(ip & mask | !mask),
    })
}
fn class_name(class: &str) -> &str {
    match class {
        "1" => "tests",
        "2" => "samples",
        "3" => "irc_drones",
        "5" => "bottler",
        "6" => "unknown_worms_spambots",
        "7" => "ddos_drones",
        "8" => "socks_proxies",
        "9" => "http_proxies",
        "10" => "proxychains",
        "11" => "web_page_proxies",
        "12" => "open_dns_resolvers",
        "13" => "bruteforce_attackers",
        "14" => "wingate_proxies",
        "15" => "compromised",
        "16" => "autorooting_worms",
        "17" => "auto_botnets",
        "18" => "dns_mx_on_irc",
        "19" => "abused_vpn_services",
        "255" => "uncategorized",
        _ => "unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn class_selection_exclusions_and_malformed_records() {
        let data = b"1.1.1.1\n127.99.1.1\n!127.0.0.1\n:17:\n2.2.2.3/024\n01.2.3.4\n9.9.9.9/99 :ignored\n# comment\n:8:\n3.3.3.3\n$DATASET ignored custom\n4.4.4.4\n$DATASET incomplete\n5.5.5.5\n";
        let mut parsed =
            Buildzone::new(&data[..], &["auto_botnets".into(), "custom".into()], false);
        let mut ranges = Vec::new();
        while let Some(batch) = parsed.next_batch().unwrap() {
            ranges.extend(batch.iter().map(|r| (r.from.0, r.to.0)));
        }
        assert_eq!(
            ranges,
            vec![
                (0x01010101, 0x01010101),
                (0x02020200, 0x020202ff),
                (0x04040404, 0x04040404),
                (0x05050505, 0x05050505)
            ]
        );
        assert_eq!(parsed.warnings, 2);
        let mut excluded = Buildzone::new(&data[..], &[], true);
        let batch = excluded.next_batch().unwrap().unwrap();
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0].from.0, 0x7f000001);
    }
    #[test]
    fn scanner_bound_counts_delimiter_and_batches_stay_bounded() {
        let mut data = vec![b' '; RECORD_LIMIT - 1];
        data.push(b'\n');
        assert!(Buildzone::new(&data[..], &[], false)
            .next_batch()
            .unwrap()
            .is_none());
        data.push(b' ');
        data[RECORD_LIMIT - 1] = b' ';
        assert!(Buildzone::new(&data[..], &[], false).next_batch().is_err());
        let data = b"1.2.3.4\n".repeat(600);
        let mut source = Buildzone::new(&data[..], &[], false);
        for n in [256, 256, 88] {
            assert_eq!(source.next_batch().unwrap().unwrap().len(), n);
        }
        assert!(source.next_batch().unwrap().is_none());
    }
}
