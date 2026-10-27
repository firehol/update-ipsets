//! Bounded, lenient IPv4 ingestion over the shared C-compatible grammar.
use crate::{catalog::ProcessorStep, extract::Pipeline, log};
use iprange_livedb::{AddressRange, FeedName};
use iprange_text::{classify_v4, colons, cstr, parse_token, Family, FamilyImpl, LineOutcome};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    io::{self, BufRead, BufReader, Read, Write},
    sync::Arc,
};
const MAX_RECORD: usize = 1023;
const DNS_BATCH: usize = 256;
const DIAGNOSTICS: u64 = 10;
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counts {
    pub lines: u64,
    pub ranges: u64,
    pub invalid_lines: u64,
    pub overlong_lines: u64,
    pub warnings: u64,
    pub dns_requests: u64,
    pub dns_failed: u64,
    pub ipv6_dropped: u64,
    pub diagnostics: u64,
}
trait Resolve {
    fn request(&mut self, host: &str) -> bool;
    fn drain(&mut self) -> Vec<Result<Vec<u32>, ()>>;
}
struct Quiet;
impl iprange_text::DiagnosticSink for Quiet {
    fn line(&self, _: &str) {}
}
struct Dns {
    resolver: iprange_text::dns::Resolver,
    submitted: usize,
    batch_start: usize,
}
impl Dns {
    fn new() -> Self {
        Self {
            resolver: iprange_text::dns::Resolver::new(
                5,
                true,
                false,
                Family::V4,
                false,
                Arc::new(Quiet),
            ),
            submitted: 0,
            batch_start: 0,
        }
    }
}
impl Resolve for Dns {
    fn request(&mut self, host: &str) -> bool {
        if self.resolver.request(host).is_err() {
            return false;
        }
        self.submitted += 1;
        true
    }
    fn drain(&mut self) -> Vec<Result<Vec<u32>, ()>> {
        let replies = self.resolver.drain();
        let mut addresses = vec![Vec::new(); self.submitted - self.batch_start];
        for reply in replies {
            if let Ok(values) = reply.result {
                if let Some(group) = addresses.get_mut(reply.seq - self.batch_start) {
                    group.extend(values.into_iter().map(|a| a as u32));
                }
            }
        }
        self.batch_start = self.submitted;
        addresses
            .into_iter()
            .map(|values| {
                if values.is_empty() {
                    Err(())
                } else {
                    Ok(values)
                }
            })
            .collect()
    }
}
impl Drop for Dns {
    fn drop(&mut self) {
        let _ = self.resolver.finish();
    }
}
/// Streams unsorted ranges; bad input lines are counted and skipped.
/// Dropping the iterator joins any outstanding DNS work, even after I/O errors.
pub struct Parser<R: Read, W> {
    reader: BufReader<crate::extract::Reader<R>>,
    diagnostics: W,
    feed: FeedName,
    legacy: Option<crate::extract_legacy::Pipeline>,
    dns: Box<dyn Resolve>,
    pending: usize,
    ready: VecDeque<AddressRange<u32>>,
    counts: Counts,
    done: bool,
}
impl<R: BufRead, W: Write> Parser<R, W> {
    pub fn new(
        reader: R,
        processors: &[ProcessorStep],
        feed: FeedName,
        diagnostics: W,
    ) -> io::Result<Self> {
        Self::with_resolver(reader, processors, feed, diagnostics, Box::new(Dns::new()))
    }
    pub(crate) fn legacy(
        reader: R,
        processors: &[ProcessorStep],
        feed: FeedName,
        diagnostics: W,
    ) -> io::Result<Self> {
        let legacy = crate::extract_legacy::Pipeline::new(processors)?;
        let mut parser = Self::new(reader, &[], feed, diagnostics)?;
        parser.legacy = Some(legacy);
        Ok(parser)
    }
    fn with_resolver(
        reader: R,
        processors: &[ProcessorStep],
        feed: FeedName,
        diagnostics: W,
        dns: Box<dyn Resolve>,
    ) -> io::Result<Self> {
        Ok(Self {
            reader: BufReader::new(Pipeline::new(processors)?.reader(reader)),
            diagnostics,
            feed,
            legacy: None,
            dns,
            pending: 0,
            ready: VecDeque::new(),
            counts: Counts::default(),
            done: false,
        })
    }
    pub fn counts(&self) -> &Counts {
        &self.counts
    }
    fn diagnostic(&mut self, reason: &str) {
        if self.counts.diagnostics < DIAGNOSTICS {
            if reason == "dns_failed" {
                log::line(
                    &mut self.diagnostics,
                    format_args!("feed={} reason={reason}", self.feed.as_str()),
                );
            } else {
                log::line(
                    &mut self.diagnostics,
                    format_args!(
                        "feed={} line={} reason={reason}",
                        self.feed.as_str(),
                        self.counts.lines
                    ),
                );
            }
            self.counts.diagnostics += 1;
        }
    }
    fn add(&mut self, range: iprange_text::Range<u32>) {
        self.ready.push_back(AddressRange {
            from: range.lo,
            to: range.hi,
        });
    }
    fn invalid(&mut self) {
        self.counts.invalid_lines += 1;
        self.diagnostic("invalid_record");
    }
    fn drain(&mut self) {
        for reply in self.dns.drain() {
            match reply {
                Ok(addresses) if !addresses.is_empty() => {
                    for a in addresses {
                        self.ready.push_back(AddressRange { from: a, to: a });
                    }
                }
                Ok(_) | Err(()) => {
                    self.counts.dns_failed += 1;
                    self.diagnostic("dns_failed");
                }
            }
        }
        self.pending = 0;
    }
    fn classify(&mut self, line: &[u8]) {
        let line = cstr(line);
        match classify_v4(line, self.counts.lines as usize) {
            LineOutcome::Empty => {}
            LineOutcome::OneIp(token) => match parse_token::<u32>(&token, 32, true) {
                Ok(r) => self.add(r),
                Err(_) => self.invalid(),
            },
            LineOutcome::TwoIps(a, b) => match (
                parse_token::<u32>(&a, 32, true),
                parse_token::<u32>(&b, 32, true),
            ) {
                (Ok(a), Ok(b)) => self.add(iprange_text::Range {
                    lo: a.lo.min(b.lo),
                    hi: a.hi.max(b.hi),
                }),
                _ => self.invalid(),
            },
            LineOutcome::WarnedRange { first, .. } => {
                self.counts.warnings += 1;
                self.diagnostic("range_warning");
                match parse_token::<u32>(&first, 32, true) {
                    Ok(r) => self.add(r),
                    Err(_) => self.invalid(),
                }
            }
            LineOutcome::Hostname(host) => {
                self.counts.dns_requests += 1;
                if self.dns.request(&host) {
                    self.pending += 1;
                    if self.pending >= DNS_BATCH {
                        self.drain();
                    }
                } else {
                    self.counts.dns_failed += 1;
                    self.diagnostic("dns_request_failed");
                }
            }
            LineOutcome::Invalid if colons(line) >= 2 => match u32::convert_foreign(
                &String::from_utf8_lossy(iprange_text::grammar::skip_ws(line)),
            ) {
                Some(r) => self.add(r),
                None => self.counts.ipv6_dropped += 1,
            },
            LineOutcome::Invalid => self.invalid(),
        }
    }
}
impl<R: BufRead, W: Write> Iterator for Parser<R, W> {
    type Item = io::Result<AddressRange<u32>>;
    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(range) = self.ready.pop_front() {
                self.counts.ranges += 1;
                return Some(Ok(range));
            }
            if self.done {
                return None;
            }
            match record(&mut self.reader) {
                Err(e) => {
                    self.done = true;
                    return Some(Err(e));
                }
                Ok(None) => {
                    self.done = true;
                    self.drain();
                }
                Ok(Some((line, overlong))) => {
                    self.counts.lines += 1;
                    if overlong {
                        self.counts.overlong_lines += 1;
                        self.diagnostic("overlong_record");
                        continue;
                    }
                    let line = if let Some(pipeline) = &self.legacy {
                        pipeline.line(&line, self.counts.lines == 1)
                    } else {
                        line
                    };
                    self.classify(&line);
                }
            }
        }
    }
}
/// Retain at most 1023 bytes, but drain the complete physical record.
fn record(reader: &mut impl BufRead) -> io::Result<Option<(Vec<u8>, bool)>> {
    let mut line = Vec::with_capacity(MAX_RECORD);
    let mut overlong = false;
    let mut seen = false;
    loop {
        let buf = reader.fill_buf()?;
        if buf.is_empty() {
            return Ok(seen.then_some((line, overlong)));
        }
        seen = true;
        let newline = buf.iter().position(|&b| b == b'\n');
        let used = newline.unwrap_or(buf.len());
        let keep = used.min(MAX_RECORD - line.len());
        line.extend_from_slice(&buf[..keep]);
        overlong |= keep < used;
        reader.consume(used + usize::from(newline.is_some()));
        if newline.is_some() {
            return Ok(Some((line, overlong)));
        }
    }
}
#[cfg(test)]
mod tests;
