use super::*;

#[derive(Default)]
struct Rows {
    previous: u64,
    count: usize,
    unordered: usize,
    padded: usize,
    corrected: usize,
    started: bool,
}

impl Rows {
    // Borrow the input until the first edit. Copy unchanged runs together.
    fn normalize<'a>(
        &mut self,
        input: &'a [u8],
        edits: &'a mut Vec<u8>,
        dshield: bool,
    ) -> io::Result<&'a [u8]> {
        let text = std::str::from_utf8(input).map_err(|_| bad())?;
        edits.clear();
        let mut copied = 0;
        let mut offset = 0;
        for raw in text.split_inclusive('\n') {
            let line = match raw.strip_suffix('\n') {
                Some(s) => s.strip_suffix('\r').unwrap_or(s),
                None => raw,
            };
            let first = !self.started;
            self.started = true;
            let mut out = line;
            if first
                && !line
                    .trim_start_matches('\0')
                    .starts_with(|c: char| c.is_ascii_digit())
            {
                if line == "DateTime,AddedIPs,RemovedIPs" {
                    out = "DateTime,IPsAdded,IPsRemoved";
                }
            } else if !line.is_empty() {
                if dshield && line == "11527305403,19,5120" {
                    self.corrected += 1;
                    out = "1527305403,19,5120";
                }
                let (time, _) = out.split_once(',').ok_or_else(bad)?;
                let numeric = time.trim_start_matches('\0');
                let stamp: u64 = number(numeric)?;
                self.padded += usize::from(numeric.len() != time.len());
                self.unordered += usize::from(stamp <= self.previous);
                self.previous = stamp;
                self.count += 1;
            }
            if out.len() + 1 != raw.len() || out != line {
                edits.extend_from_slice(&input[copied..offset]);
                edits.extend_from_slice(out.as_bytes());
                edits.push(b'\n');
                copied = offset + raw.len();
            }
            offset += raw.len();
        }
        if copied == 0 {
            return Ok(input);
        }
        edits.extend_from_slice(&input[copied..]);
        Ok(edits)
    }
}

pub(super) fn ledgers(
    base: &Path,
    lib: &Path,
    p: &Paths,
    a: &mut Audit,
    pending: &Completion,
) -> io::Result<()> {
    for name in ["history.csv", "changesets.csv", "retention.csv"] {
        let path = lib.join(name);
        if !path.try_exists()? {
            continue;
        }
        let key = source_key(base, &path)?;
        let mut reader = File::open(&path)?;
        let mut block = vec![0; 256 * 1024];
        let mut filled = reader.read(&mut block)?;
        let mut original = Sha256::new();
        if filled == 0 {
            a.source
                .insert(key, SourceDigest(original.finalize().into()));
            continue;
        }
        let dest = p.dir.join(name);
        let mut file = File::create_new(&dest)?;
        let mut rows = Rows::default();
        let mut edits = Vec::new();
        let mut changed = None;
        let mut length = 0u64;
        let dshield = p.feed.as_str() == "dshield" && name == "history.csv";
        let mut eof = false;
        while filled != 0 {
            // Search only newly read bytes. A single long line can span blocks.
            let mut scanned = 0;
            let end = loop {
                if let Some(i) = block[scanned..filled].iter().rposition(|&b| b == b'\n') {
                    break scanned + i + 1;
                }
                if filled == block.len() {
                    block.resize(block.len() * 2, 0);
                }
                scanned = filled;
                let n = reader.read(&mut block[filled..])?;
                if n == 0 {
                    eof = true;
                    break filled;
                }
                filled += n;
            };
            let input = &block[..end];
            let output = rows.normalize(input, &mut edits, dshield)?;
            if changed.is_none() && output.as_ptr() != input.as_ptr() {
                changed = Some(original.clone());
            }
            original.update(input);
            if let Some(hash) = &mut changed {
                hash.update(output);
            }
            file.write_all(output)?;
            length += output.len() as u64;
            if eof {
                break;
            }
            block.copy_within(end..filled, 0);
            filled -= end;
            filled += reader.read(&mut block[filled..])?;
        }
        let source = SourceDigest(original.finalize().into());
        let expected = changed.map_or(source.0, |h| h.finalize().into());
        let digest = crate::hash::hex(&expected);
        pending
            .send(PendingFile {
                file,
                path: dest,
                length,
                digest: digest.clone(),
                raw: false,
            })
            .map_err(|_| bad())?;
        a.source.insert(key, source);
        a.padded_timestamps += rows.padded;
        a.corrected += rows.corrected;
        a.ledgers
            .insert(name.into(), (rows.count, rows.unordered, digest));
    }
    Ok(())
}

#[test]
fn edits_after_unchanged_blocks_preserve_row_statistics() {
    let mut rows = Rows::default();
    let mut edits = Vec::new();
    let first = b"DateTime,Entries,UniqueIPs\n200,1,2\n";
    assert_eq!(rows.normalize(first, &mut edits, true).unwrap(), first);
    assert!(edits.is_empty());
    assert_eq!(
        rows.normalize(
            b"201,3,4\n\0\x00199,1,2\r\n11527305403,19,5120\n202,5,6",
            &mut edits,
            true
        )
        .unwrap(),
        b"201,3,4\n\0\x00199,1,2\n1527305403,19,5120\n202,5,6\n"
    );
    assert_eq!(
        (rows.count, rows.unordered, rows.padded, rows.corrected),
        (5, 2, 1, 1)
    );
}
