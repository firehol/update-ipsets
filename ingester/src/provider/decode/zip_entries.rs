//! A bounded central-directory walk preserves duplicate entries in input order.
use iprange_livedb::CancellationToken;
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
};
fn invalid() -> io::Error {
    crate::provider::invalid("invalid provider ZIP directory")
}
fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(b[at..at + 2].try_into().unwrap())
}
fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}
fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}
pub(super) struct Directory {
    file: super::errors::Raw,
    start: u64,
    end: u64,
    base: i64,
    count: u64,
}
pub(super) struct Entry {
    pub next: u64,
    pub name: Vec<u8>,
    pub size: u64,
    bytes: Vec<u8>,
}
impl Directory {
    pub fn open(mut file: File, cancel: &CancellationToken) -> io::Result<Self> {
        super::errors::check(cancel)?;
        let size = file.metadata()?.len();
        let take = size.min(65557);
        file.seek(SeekFrom::End(-(take as i64)))?;
        let mut tail = vec![0; take as usize];
        file.read_exact(&mut tail)?;
        let at = (0..tail.len().saturating_sub(21))
            .rev()
            .find(|&i| {
                tail[i..].starts_with(b"PK\x05\x06")
                    && i + 22 + u16_at(&tail, i + 20) as usize == tail.len()
            })
            .ok_or_else(invalid)?;
        let footer = &tail[at..];
        let position = size - take + at as u64;
        if u16_at(footer, 4) != 0
            || u16_at(footer, 6) != 0
            || u16_at(footer, 8) != u16_at(footer, 10)
        {
            return Err(invalid());
        }
        let mut count = u16_at(footer, 10) as u64;
        let mut bytes = u32_at(footer, 12) as u64;
        let mut offset = u32_at(footer, 16) as u64;
        let mut end = position;
        if count == u16::MAX as u64 || bytes == u32::MAX as u64 || offset == u32::MAX as u64 {
            if position < 20 {
                return Err(invalid());
            }
            file.seek(SeekFrom::Start(position - 20))?;
            let mut locator = [0; 20];
            file.read_exact(&mut locator)?;
            if &locator[..4] != b"PK\x06\x07"
                || u32_at(&locator, 4) != 0
                || u32_at(&locator, 16) != 1
            {
                return Err(invalid());
            }
            let zpos = u64_at(&locator, 8);
            if zpos.checked_add(56).is_none_or(|v| v > position - 20) {
                return Err(invalid());
            }
            file.seek(SeekFrom::Start(zpos))?;
            let mut z = [0; 56];
            file.read_exact(&mut z)?;
            let length = u64_at(&z, 4);
            if &z[..4] != b"PK\x06\x06"
                || length < 44
                || zpos.checked_add(12).and_then(|n| n.checked_add(length)) != Some(position - 20)
                || u32_at(&z, 16) != 0
                || u32_at(&z, 20) != 0
                || u64_at(&z, 24) != u64_at(&z, 32)
            {
                return Err(invalid());
            }
            count = u64_at(&z, 32);
            bytes = u64_at(&z, 40);
            offset = u64_at(&z, 48);
            end = zpos;
        }
        if count
            .checked_mul(1024)
            .and_then(|n| n.checked_add(bytes))
            .is_none_or(|n| n > 64 * 1024 * 1024)
        {
            return Err(crate::provider::invalid(
                "provider ZIP directory resource limit",
            ));
        }
        let mut start = end.checked_sub(bytes).ok_or_else(invalid)?;
        let mut base = start as i64 - i64::try_from(offset).map_err(|_| invalid())?;
        // A positive displacement can mean prepended bytes or a gap before
        // the footer. Like Go, prefer a directory at its declared offset.
        if base > 0 && count != 0 && bytes >= 46 {
            file.seek(SeekFrom::Start(offset))?;
            let mut first = [0; 46];
            file.read_exact(&mut first)?;
            let length = 46
                + [28, 30, 32]
                    .iter()
                    .map(|&at| u64::from(u16_at(&first, at)))
                    .sum::<u64>();
            if first.starts_with(b"PK\x01\x02") && length <= bytes {
                start = offset;
                base = 0;
            }
        }
        let mut directory = Self {
            file: super::errors::Raw(file, cancel.clone()),
            start,
            end: start + bytes,
            base,
            count,
        };
        let mut position = start;
        for _ in 0..count {
            position = directory.entry(position)?.next;
        }
        if position != directory.end {
            return Err(invalid());
        }
        // A gap cannot hide another member outside the declared directory.
        if end - position >= 46 {
            directory.file.seek(SeekFrom::Start(position))?;
            let mut magic = [0; 4];
            directory.file.read_exact(&mut magic)?;
            if &magic == b"PK\x01\x02" {
                return Err(invalid());
            }
        }
        Ok(directory)
    }
    pub fn start(&self) -> u64 {
        self.start
    }
    pub fn end(&self) -> u64 {
        self.end
    }
    pub fn count(&self) -> u64 {
        self.count
    }
    pub fn entry(&mut self, position: u64) -> io::Result<Entry> {
        if position < self.start || position.checked_add(46).is_none_or(|n| n > self.end) {
            return Err(invalid());
        }
        self.file.seek(SeekFrom::Start(position))?;
        let mut header = [0; 46];
        self.file.read_exact(&mut header)?;
        if &header[..4] != b"PK\x01\x02" || !matches!(u16_at(&header, 34), 0 | 65535) {
            return Err(invalid());
        }
        let name_len = u16_at(&header, 28) as usize;
        let extra_len = u16_at(&header, 30) as usize;
        let comment_len = u16_at(&header, 32) as usize;
        let next = position + 46 + (name_len + extra_len + comment_len) as u64;
        if next > self.end {
            return Err(invalid());
        }
        let mut bytes = header.to_vec();
        bytes.resize(46 + name_len + extra_len + comment_len, 0);
        self.file.read_exact(&mut bytes[46..])?;
        let name = bytes[46..46 + name_len].to_vec();
        let mut local = u32_at(&header, 42) as u64;
        let mut size = u32_at(&header, 24) as u64;
        let mut compressed = u32_at(&header, 20) as u64;
        if local == u32::MAX as u64
            || compressed == u32::MAX as u64
            || u32_at(&header, 24) == u32::MAX
            || u16_at(&header, 34) == u16::MAX
        {
            let extra = &bytes[46 + name_len..46 + name_len + extra_len];
            let mut pos = 0;
            let mut found = false;
            while pos + 4 <= extra.len() {
                let kind = u16_at(extra, pos);
                let len = u16_at(extra, pos + 2) as usize;
                pos += 4;
                if pos + len > extra.len() {
                    return Err(invalid());
                }
                if kind == 1 {
                    let value = &extra[pos..pos + len];
                    let mut field = 0;
                    if u32_at(&header, 24) == u32::MAX {
                        if field + 8 > value.len() {
                            return Err(invalid());
                        }
                        size = u64_at(value, field);
                        field += 8;
                    }
                    if compressed == u32::MAX as u64 {
                        if field + 8 > value.len() {
                            return Err(invalid());
                        }
                        compressed = u64_at(value, field);
                        field += 8;
                    }
                    if local == u32::MAX as u64 {
                        if field + 8 > value.len() {
                            return Err(invalid());
                        }
                        local = u64_at(value, field);
                        field += 8;
                    }
                    if u16_at(&header, 34) == u16::MAX
                        && (field + 4 > value.len() || u32_at(value, field) != 0)
                    {
                        return Err(invalid());
                    }
                    found = true;
                    break;
                }
                pos += len;
            }
            if !found {
                return Err(invalid());
            }
        }
        local = local.checked_add_signed(self.base).ok_or_else(invalid)?;
        if local.checked_add(30).is_none_or(|n| n > self.start) || local > u32::MAX as u64 {
            return Err(invalid());
        }
        self.file.seek(SeekFrom::Start(local))?;
        let mut lh = [0; 30];
        self.file.read_exact(&mut lh)?;
        if &lh[..4] != b"PK\x03\x04" {
            return Err(invalid());
        }
        let data = local + 30 + u16_at(&lh, 26) as u64 + u16_at(&lh, 28) as u64;
        if data.checked_add(compressed).is_none_or(|n| n > self.start) {
            return Err(invalid());
        }
        bytes[34..36].copy_from_slice(&0u16.to_le_bytes());
        bytes[42..46].copy_from_slice(&(local as u32).to_le_bytes());
        if name.ends_with(b"/") && size != 0 {
            return Err(invalid());
        }
        Ok(Entry {
            next,
            name,
            size,
            bytes,
        })
    }
    pub fn archive(&mut self, entry: Entry) -> io::Result<zip::ZipArchive<View<'_>>> {
        let length = u32::try_from(entry.bytes.len()).map_err(|_| invalid())?;
        let offset = u32::try_from(self.start).map_err(|_| invalid())?;
        let mut tail = entry.bytes;
        tail.extend_from_slice(b"PK\x05\x06\0\0\0\0\x01\0\x01\0");
        tail.extend(length.to_le_bytes());
        tail.extend(offset.to_le_bytes());
        tail.extend([0, 0]);
        let view = View {
            file: &mut self.file,
            prefix: self.start,
            tail,
            position: 0,
        };
        zip::ZipArchive::with_config(
            zip::read::Config {
                archive_offset: zip::read::ArchiveOffset::Known(0),
            },
            view,
        )
        .map_err(super::errors::zip)
    }
}
pub(super) struct View<'a> {
    file: &'a mut super::errors::Raw,
    prefix: u64,
    tail: Vec<u8>,
    position: u64,
}
impl Read for View<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let n = if self.position < self.prefix {
            self.file.seek(SeekFrom::Start(self.position))?;
            let length = out.len().min((self.prefix - self.position) as usize);
            self.file.read(&mut out[..length])?
        } else {
            let offset = (self.position - self.prefix).min(self.tail.len() as u64) as usize;
            let n = out.len().min(self.tail.len() - offset);
            out[..n].copy_from_slice(&self.tail[offset..offset + n]);
            n
        };
        self.position += n as u64;
        Ok(n)
    }
}
impl Seek for View<'_> {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let position = match from {
            SeekFrom::Start(n) => n as i128,
            SeekFrom::End(n) => (self.prefix + self.tail.len() as u64) as i128 + n as i128,
            SeekFrom::Current(n) => self.position as i128 + n as i128,
        };
        self.position = u64::try_from(position).map_err(|_| invalid())?;
        Ok(self.position)
    }
}
