//! Bounded extraction before C-compatible address-record parsing.
pub(crate) mod csv;
mod document;
mod hostname;
mod json;
mod lines;
mod regexp;
use crate::catalog::ProcessorStep;
use flate2::read::MultiGzDecoder;
use std::io::{self, BufRead, BufReader, Cursor, Read};
pub(crate) const UNEXPECTED_HTML: &str = "unexpected HTML document in structured feed";
pub const STAGE_LIMIT: u64 = 500 * 1024 * 1024;
pub const MATERIALIZE_LIMIT: usize = 64 * 1024 * 1024;

#[derive(Debug)]
pub(crate) struct InputFailure(pub &'static str);
impl std::fmt::Display for InputFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for InputFailure {}
pub(crate) fn invalid_body(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, InputFailure(message))
}
// CSV supplies one physical line at a time. Never retain the header bytes.
#[derive(Default)]
enum Header {
    #[default]
    Start,
    Until(&'static [u8]),
    Doctype,
    Done,
}
impl Header {
    fn check(&mut self, input: &[u8]) -> io::Result<()> {
        if matches!(self, Self::Done) {
            return Ok(());
        }
        let mut body = input.strip_prefix(b"\xef\xbb\xbf").unwrap_or(input);
        loop {
            body = body.trim_ascii_start();
            if body.is_empty() {
                return Ok(());
            }
            if let Self::Until(end) = *self {
                let Some(pos) = body.windows(end.len()).position(|w| w == end) else {
                    return Ok(());
                };
                body = &body[pos + end.len()..];
                *self = Self::Start;
                continue;
            }
            let token = body
                .split(|b| b.is_ascii_whitespace() || matches!(b, b'>' | b'/'))
                .next()
                .unwrap_or_default();
            if matches!(self, Self::Doctype) {
                if token.eq_ignore_ascii_case(b"html") {
                    return Err(invalid_body(UNEXPECTED_HTML));
                }
            } else if body.starts_with(b"<?xml") {
                *self = Self::Until(b"?>");
                body = &body[5..];
                continue;
            } else if body.starts_with(b"<!--") {
                *self = Self::Until(b"-->");
                body = &body[4..];
                continue;
            } else if token.eq_ignore_ascii_case(b"<!doctype") {
                *self = Self::Doctype;
                body = &body[token.len()..];
                continue;
            } else if token.eq_ignore_ascii_case(b"<html") {
                return Err(invalid_body(UNEXPECTED_HTML));
            }
            *self = Self::Done;
            return Ok(());
        }
    }
}
pub(crate) fn input_failure(error: &io::Error) -> Option<&'static str> {
    error.get_ref()?.downcast_ref::<InputFailure>().map(|e| e.0)
}
#[derive(Debug)]
struct RawFailure(io::Error);
impl std::fmt::Display for RawFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}
impl std::error::Error for RawFailure {}

enum Step {
    Copy,
    Gzip,
    Line(lines::Filter),
    Csv(usize),
    Document(document::Document),
}
pub struct Pipeline(Vec<Step>);
impl Pipeline {
    pub fn new(steps: &[ProcessorStep]) -> io::Result<Self> {
        let mut compiled = Vec::new();
        for step in steps {
            match step.name.as_str() {
                "" | "cat" | "$CAT_CMD" | "passthrough" => compiled.push(Step::Copy),
                "gunzip" => compiled.push(Step::Gzip),
                "csv_column" | "csv_comma_first_column" => {
                    compiled.push(Step::Csv(lines::index(step, "index")?))
                }
                "p2p_blocklist"
                | "p2p_gz"
                | "p2p_blocklist_ips"
                | "p2p_gz_ips"
                | "p2p_blocklist_proxy"
                | "p2p_gz_proxy" => {
                    compiled.push(Step::Gzip);
                    compiled.push(Step::Line(lines::Filter::new(step)?));
                }
                "gz_proxyrss" => {
                    compiled.push(Step::Gzip);
                    compiled.push(Step::Document(
                        document::Document::new(step)?.expect("known document"),
                    ));
                }
                _ => {
                    if let Some(document) = document::Document::new(step)? {
                        compiled.push(Step::Document(document));
                    } else {
                        compiled.push(Step::Line(lines::Filter::new(step)?));
                    }
                }
            }
        }
        Ok(Self(compiled))
    }
    pub fn reader<R: Read>(self, input: R) -> Reader<R> {
        let mut reader = Reader::raw(input);
        for step in self.0 {
            let inner = match step {
                Step::Copy => continue,
                Step::Gzip => Node::Gzip(Box::new(MultiGzDecoder::new(reader))),
                Step::Csv(index) => Node::Csv(Box::new(csv::Csv::new(reader, index))),
                Step::Document(step) => Node::Document(Box::new(DocumentReader {
                    input: Some(reader),
                    step,
                    output: Cursor::new(Vec::new()),
                })),
                Step::Line(filter) => Node::Line(Box::new(LineReader {
                    input: BufReader::new(reader),
                    filter,
                    first: true,
                    output: Cursor::new(Vec::new()),
                })),
            };
            reader = Reader {
                inner,
                remaining: STAGE_LIMIT,
            };
        }
        reader
    }
}
/// Each node owns its input; no background producers or unbounded pipes.
pub struct Reader<R: Read> {
    inner: Node<R>,
    remaining: u64,
}
enum Node<R: Read> {
    Raw(R),
    Gzip(Box<MultiGzDecoder<Reader<R>>>),
    Line(Box<LineReader<R>>),
    Csv(Box<csv::Csv<Reader<R>>>),
    Document(Box<DocumentReader<R>>),
}
impl<R: Read> Reader<R> {
    pub(crate) fn raw(input: R) -> Self {
        Self {
            inner: Node::Raw(input),
            remaining: STAGE_LIMIT,
        }
    }
    fn read_inner(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let result = match &mut self.inner {
            Node::Raw(input) => input
                .read(out)
                .map_err(|e| io::Error::new(e.kind(), RawFailure(e))),
            Node::Gzip(input) => input.read(out).map_err(|e| {
                if e.get_ref().is_some_and(|inner| inner.is::<RawFailure>())
                    || input_failure(&e).is_some()
                {
                    e
                } else {
                    invalid_body("invalid gzip input")
                }
            }),
            Node::Line(input) => input.read(out),
            Node::Csv(input) => input.read(out),
            Node::Document(input) => input.read(out),
        };
        result.map_err(|e| {
            if input_failure(&e).is_some()
                || e.get_ref().is_some_and(|inner| inner.is::<RawFailure>())
            {
                e
            } else {
                io::Error::new(e.kind(), RawFailure(e))
            }
        })
    }
}
struct DocumentReader<R: Read> {
    input: Option<Reader<R>>,
    step: document::Document,
    output: Cursor<Vec<u8>>,
}
impl<R: Read> Read for DocumentReader<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        if let Some(mut input) = self.input.take() {
            let bytes = document::read_bounded(&mut input)?;
            self.output = Cursor::new(self.step.run(&bytes)?);
        }
        self.output.read(out)
    }
}
impl<R: Read> Read for Reader<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        if self.remaining == 0 {
            let mut probe = [0];
            return match self.read_inner(&mut probe)? {
                0 => Ok(0),
                _ => Err(invalid_body("processor stage exceeds byte limit")),
            };
        }
        let allowed = out.len().min(self.remaining as usize);
        let n = self.read_inner(&mut out[..allowed])?;
        self.remaining -= n as u64;
        Ok(n)
    }
}
struct LineReader<R: Read> {
    input: BufReader<Reader<R>>,
    filter: lines::Filter,
    first: bool,
    output: Cursor<Vec<u8>>,
}
impl<R: Read> Read for LineReader<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        loop {
            let n = self.output.read(out)?;
            if n != 0 {
                return Ok(n);
            }
            let mut line = Vec::new();
            let mut limited = self.input.by_ref().take(MATERIALIZE_LIMIT as u64 + 1);
            if limited.read_until(b'\n', &mut line)? == 0 {
                return Ok(0);
            }
            if line.len() > MATERIALIZE_LIMIT {
                return Err(invalid_body(
                    "processor record exceeds materialization limit",
                ));
            }
            let mut bytes = line.as_slice();
            if self.first {
                bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
                self.first = false;
            }
            while bytes.last().is_some_and(|b| matches!(b, b'\r' | b'\n')) {
                bytes = &bytes[..bytes.len() - 1];
            }
            self.output = Cursor::new(self.filter.apply(bytes)?);
        }
    }
}
#[cfg(test)]
mod tests;
