//! Go CSV quote and CR rules, with bounded record storage.
use super::{lines::trim, Header, MATERIALIZE_LIMIT};
use std::io::{self, BufRead, BufReader, Cursor, Read};
pub(super) struct Csv<R: Read> {
    input: BufReader<R>,
    index: usize,
    header: Header,
    output: Cursor<Vec<u8>>,
}
impl<R: Read> Csv<R> {
    pub(super) fn new(input: R, index: usize) -> Self {
        Self {
            input: BufReader::new(input),
            index,
            header: Header::default(),
            output: Cursor::new(Vec::new()),
        }
    }
}
fn physical(reader: &mut impl BufRead, remaining: usize) -> io::Result<Vec<u8>> {
    let mut line = Vec::new();
    reader
        .take(remaining as u64 + 1)
        .read_until(b'\n', &mut line)?;
    if line.len() > remaining {
        return Err(super::invalid_body(
            "CSV record exceeds materialization limit",
        ));
    }
    if line.ends_with(b"\r\n") {
        line.pop();
        line.pop();
        line.push(b'\n');
    } else if !line.ends_with(b"\n") && line.ends_with(b"\r") {
        line.pop();
    }
    Ok(line)
}
pub(super) fn record(
    reader: &mut impl BufRead,
    lazy: bool,
    comments: bool,
    header: &mut Header,
) -> io::Result<Option<Vec<Vec<u8>>>> {
    parse(reader, lazy, comments, MATERIALIZE_LIMIT, header)
}
pub(crate) fn record_bounded(
    reader: &mut impl BufRead,
    lazy: bool,
    comments: bool,
    limit: usize,
) -> io::Result<Option<Vec<Vec<u8>>>> {
    parse(reader, lazy, comments, limit, &mut Header::Done)
}
fn parse(
    reader: &mut impl BufRead,
    lazy: bool,
    comments: bool,
    limit: usize,
    header: &mut Header,
) -> io::Result<Option<Vec<Vec<u8>>>> {
    let mut line = loop {
        let line = physical(reader, limit)?;
        if line.is_empty() {
            return Ok(None);
        }
        if line == b"\n" || (comments && line.starts_with(b"#")) {
            continue;
        }
        header.check(&line)?;
        break line;
    };
    let mut consumed = line.len();
    let mut pos = 0;
    let mut row = Vec::new();
    let mut retained = 0;
    loop {
        let mut field = Vec::new();
        let quoted = line.get(pos) == Some(&b'"');
        if quoted {
            pos += 1;
        }
        let end_record = loop {
            if pos == line.len() {
                if !quoted {
                    break true;
                }
                line = physical(reader, limit - consumed)?;
                pos = 0;
                consumed += line.len();
                if line.is_empty() {
                    if lazy {
                        break true;
                    }
                    return Err(super::invalid_body("invalid CSV quote"));
                }
            }
            let b = line[pos];
            pos += 1;
            if quoted {
                if b != b'"' {
                    field.push(b);
                    continue;
                }
                match line.get(pos) {
                    Some(b'"') => {
                        field.push(b'"');
                        pos += 1;
                    }
                    Some(b',') => {
                        pos += 1;
                        break false;
                    }
                    Some(b'\n') if pos + 1 == line.len() => break true,
                    None => break true,
                    _ if lazy => field.push(b'"'),
                    _ => return Err(super::invalid_body("invalid CSV quote")),
                }
            } else {
                match b {
                    b',' => break false,
                    b'\n' => break true,
                    b'"' if !lazy => return Err(super::invalid_body("invalid CSV quote")),
                    _ => field.push(b),
                }
            }
        };
        retained += field.len() + std::mem::size_of::<Vec<u8>>();
        if retained > limit {
            return Err(super::invalid_body(
                "CSV record exceeds materialization limit",
            ));
        }
        row.push(field);
        if end_record {
            return Ok(Some(row));
        }
    }
}
impl<R: Read> Read for Csv<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        loop {
            let n = self.output.read(out)?;
            if n != 0 {
                return Ok(n);
            }
            let Some(row) = record(&mut self.input, true, true, &mut self.header)? else {
                return Ok(0);
            };
            let value = row.get(self.index).map(|v| trim(v)).unwrap_or_default();
            let mut result = value.to_vec();
            if !result.is_empty() {
                result.push(b'\n');
            }
            self.output = Cursor::new(result);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn go_lazy_quote_and_cr_contract() {
        let mut header = Header::default();
        let mut input = b"#banner\n\n\"a\"b\",x\r\n\"a\r\nb\",c\n1\r2,x\n\"unterminated".as_slice();
        assert_eq!(
            record(&mut input, true, true, &mut header)
                .unwrap()
                .unwrap(),
            vec![b"a\"b".to_vec(), b"x".to_vec()]
        );
        assert_eq!(
            record(&mut input, true, true, &mut header)
                .unwrap()
                .unwrap(),
            vec![b"a\nb".to_vec(), b"c".to_vec()]
        );
        assert_eq!(
            record(&mut input, true, true, &mut header)
                .unwrap()
                .unwrap(),
            vec![b"1\r2".to_vec(), b"x".to_vec()]
        );
        assert_eq!(
            record(&mut input, true, true, &mut header)
                .unwrap()
                .unwrap(),
            vec![b"unterminated".to_vec()]
        );
        assert!(record(&mut b"\"a\"b\",x\n".as_slice(), false, false, &mut header).is_err());
    }
}
