//! Physical TAR records are bounded before special-header allocation.
use super::{Decoded, MAX_RECORD};
use std::io::{self, Read};

fn invalid() -> io::Error {
    crate::provider::invalid("invalid provider TAR")
}

fn string(bytes: &[u8]) -> &[u8] {
    bytes.split(|&b| b == 0).next().unwrap()
}

fn octal(mut field: &[u8]) -> io::Result<i64> {
    while matches!(field.first(), Some(0 | b' ')) {
        field = &field[1..];
    }
    while matches!(field.last(), Some(0 | b' ')) {
        field = &field[..field.len() - 1];
    }
    if field.is_empty() {
        return Ok(0);
    }
    let digits = string(field);
    if !digits.iter().all(|b| matches!(b, b'0'..=b'7')) {
        return Err(invalid());
    }
    Ok(digits.iter().fold(0, |n, &b| n * 8 + i64::from(b - b'0')))
}

fn numeric(field: &[u8]) -> io::Result<i64> {
    if field[0] & 0x80 == 0 {
        return octal(field);
    }
    // GNU numeric fields have a marker bit followed by a signed big-endian value.
    let first = ((field[0] << 1) as i8) >> 1;
    let value = field[1..]
        .iter()
        .fold(i128::from(first), |n, &b| (n << 8) | i128::from(b));
    i64::try_from(value).map_err(|_| invalid())
}

fn header(bytes: &[u8; 512]) -> io::Result<(Vec<u8>, i64)> {
    let v7 = tar::Header::from_byte_slice(bytes).as_old();
    let checksum = octal(&v7.cksum)?;
    let (mut signed, mut unsigned) = (0i64, 0i64);
    for (i, &b) in bytes.iter().enumerate() {
        let b = if (148..156).contains(&i) { b' ' } else { b };
        signed += i64::from(b as i8);
        unsigned += i64::from(b);
    }
    if checksum != unsigned && checksum != signed {
        return Err(invalid());
    }
    numeric(&v7.mode)?;
    numeric(&v7.uid)?;
    numeric(&v7.gid)?;
    numeric(&v7.mtime)?;
    let size = numeric(&v7.size)?;
    let ustar = &bytes[257..263] == b"ustar\0";
    let gnu = &bytes[257..265] == b"ustar  \0";
    let mut prefix: &[u8] = &[];
    if ustar || gnu {
        numeric(&bytes[329..337])?;
        numeric(&bytes[337..345])?;
        if gnu {
            // Go's legacy GNU writer sometimes used the time fields as a prefix.
            if [&bytes[345..357], &bytes[357..369]]
                .iter()
                .any(|f| f[0] != 0 && numeric(f).is_err())
            {
                let old = string(&bytes[345..500]);
                if old.is_ascii() {
                    prefix = old;
                }
            }
        } else if &bytes[508..512] == b"tar\0" {
            numeric(&bytes[476..488])?;
            numeric(&bytes[488..500])?;
            prefix = string(&bytes[345..476]);
        } else {
            prefix = string(&bytes[345..500]);
        }
    }
    let mut path = prefix.to_vec();
    if !prefix.is_empty() {
        path.push(b'/');
    }
    path.extend_from_slice(string(&v7.name));
    Ok((path, size))
}

fn decimal(value: &[u8]) -> io::Result<i64> {
    std::str::from_utf8(value)
        .ok()
        .and_then(|s| s.parse().ok())
        .ok_or_else(invalid)
}

fn exact(input: &mut impl Read, mut bytes: &mut [u8]) -> io::Result<()> {
    while !bytes.is_empty() {
        let n = input.read(bytes)?;
        if n == 0 {
            return Err(invalid());
        }
        bytes = &mut bytes[n..];
    }
    Ok(())
}

fn block(input: &mut impl Read) -> io::Result<Option<[u8; 512]>> {
    let mut block = [0; 512];
    if input.read(&mut block[..1])? == 0 {
        return Ok(None);
    }
    exact(input, &mut block[1..])?;
    Ok(Some(block))
}

fn padding(input: &mut impl Read, size: u64) -> io::Result<()> {
    exact(input, &mut [0; 512][..((512 - size % 512) % 512) as usize])
}

#[derive(Default)]
struct Pax {
    path: Vec<u8>,
    size: Option<i64>,
}

fn pax(bytes: &[u8], global: bool) -> io::Result<Pax> {
    const KEYS: [&[u8]; 7] = [
        b"path", b"size", b"uid", b"gid", b"atime", b"mtime", b"ctime",
    ];
    // Go applies the final value for each field. Borrow it until the header is complete.
    let mut values = [b"".as_slice(); KEYS.len()];
    let mut rest = bytes;
    while !rest.is_empty() {
        let space = rest.iter().position(|&b| b == b' ').ok_or_else(invalid)?;
        let length = usize::try_from(decimal(&rest[..space])?).map_err(|_| invalid())?;
        if length < 5 || length > rest.len() || space + 1 >= length || rest[length - 1] != b'\n' {
            return Err(invalid());
        }
        let record = &rest[space + 1..length - 1];
        let equal = record.iter().position(|&b| b == b'=').ok_or_else(invalid)?;
        let key = &record[..equal];
        let value = &record[equal + 1..];
        if key.is_empty() || key.contains(&0) {
            return Err(invalid());
        }
        if key.starts_with(b"GNU.sparse.") || key == b"SCHILY.realsize" {
            return Err(crate::provider::invalid("sparse TAR is unsupported"));
        }
        if matches!(key, b"path" | b"linkpath" | b"uname" | b"gname") && value.contains(&0) {
            return Err(invalid());
        }
        if let Some(i) = KEYS.iter().position(|&k| k == key) {
            values[i] = value;
        }
        rest = &rest[length..];
    }
    if global {
        return Ok(Pax::default());
    }
    for value in &values[2..4] {
        if !value.is_empty() {
            decimal(value)?;
        }
    }
    for value in &values[4..] {
        if !value.is_empty() {
            let mut fields = value.splitn(2, |&b| b == b'.');
            decimal(fields.next().unwrap())?;
            if !fields
                .next()
                .unwrap_or_default()
                .iter()
                .all(u8::is_ascii_digit)
            {
                return Err(invalid());
            }
        }
    }
    Ok(Pax {
        path: values[0].to_vec(),
        size: (!values[1].is_empty())
            .then(|| decimal(values[1]))
            .transpose()?,
    })
}

pub(super) fn walk(
    mut input: impl Read,
    decoded: &Decoded,
    mut visit: impl FnMut(&[u8], bool, &mut dyn Read) -> io::Result<()>,
) -> io::Result<()> {
    let mut local = Pax::default();
    let mut long_name = Vec::new();
    while let Some(bytes) = block(&mut input)? {
        if bytes.iter().all(|&b| b == 0) {
            if let Some(second) = block(&mut input)? {
                if second.iter().any(|&b| b != 0) {
                    return Err(invalid());
                }
            }
            break;
        }
        let (mut path, mut size) = header(&bytes)?;
        let kind = bytes[156];
        let header_only = matches!(kind, b'1'..=b'6');
        if size < 0 && !header_only {
            return Err(invalid());
        }
        if kind == b'S' {
            return Err(crate::provider::invalid("sparse TAR is unsupported"));
        }
        if matches!(kind, b'L' | b'K' | b'x' | b'g') {
            if size > MAX_RECORD as i64 {
                return Err(crate::provider::invalid("provider archive header limit"));
            }
            let mut special = vec![0; size as usize];
            exact(&mut input, &mut special)?;
            padding(&mut input, size as u64)?;
            match kind {
                b'L' => {
                    special.truncate(string(&special).len());
                    long_name = special;
                }
                b'x' | b'g' => {
                    local = pax(&special, kind == b'g')?;
                    if kind == b'g' {
                        long_name.clear();
                    }
                }
                _ => {}
            }
            continue;
        }
        if let Some(value) = local.size {
            size = value;
        }
        if !long_name.is_empty() {
            path = std::mem::take(&mut long_name);
        } else if !local.path.is_empty() {
            path = local.path;
        }
        local = Pax::default();
        let directory = kind == 0 && path.ends_with(b"/");
        let regular = kind == b'0' || (kind == 0 && !directory);
        let size = if header_only || directory {
            0
        } else {
            u64::try_from(size).map_err(|_| invalid())?
        };
        if size > decoded.left.get() {
            return Err(crate::provider::invalid("provider decoded-byte limit"));
        }
        let mut body = (&mut input).take(size);
        visit(&path, regular, &mut body)?;
        io::copy(&mut body, &mut io::sink())?;
        if body.limit() != 0 {
            return Err(invalid());
        }
        padding(&mut input, size)?;
    }
    io::copy(&mut input, &mut io::sink())?;
    Ok(())
}
