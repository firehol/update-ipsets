//! Bounded provider intermediates; no whole-dataset range collection.
use super::{Family, MAX_RECORD};
use iprange_livedb::CancellationToken;
use serde::{Deserialize, Serialize};
use std::{
    cell::Cell,
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    rc::Rc,
};
const WIDTH: usize = 56;
const HEAP: usize = 64 * 1024 * 1024;
pub(super) const SCRATCH: u64 = 4 * 1024 * 1024 * 1024;
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Label {
    Asn(u32, String),
    Country(String),
}
#[derive(Clone, Copy, Debug)]
pub(super) struct Row {
    pub family: u8,
    pub prefix: u8,
    pub from: u128,
    pub to: u128,
    pub label: u32,
    pub sequence: u64,
    pub revision: u32,
}
impl Row {
    fn bytes(self) -> [u8; WIDTH] {
        let mut b = [0; WIDTH];
        b[0] = self.family;
        b[1] = self.prefix;
        b[2..18].copy_from_slice(&self.from.to_le_bytes());
        b[18..34].copy_from_slice(&self.to.to_le_bytes());
        b[34..38].copy_from_slice(&self.label.to_le_bytes());
        b[38..46].copy_from_slice(&self.sequence.to_le_bytes());
        b[46..50].copy_from_slice(&self.revision.to_le_bytes());
        b
    }
    pub fn read(input: &mut impl Read) -> io::Result<Option<Self>> {
        let mut b = [0; WIDTH];
        if input.read(&mut b[..1])? == 0 {
            return Ok(None);
        }
        input.read_exact(&mut b[1..])?;
        Ok(Some(Self {
            family: b[0],
            prefix: b[1],
            from: u128::from_le_bytes(b[2..18].try_into().unwrap()),
            to: u128::from_le_bytes(b[18..34].try_into().unwrap()),
            label: u32::from_le_bytes(b[34..38].try_into().unwrap()),
            sequence: u64::from_le_bytes(b[38..46].try_into().unwrap()),
            revision: u32::from_le_bytes(b[46..50].try_into().unwrap()),
        }))
    }
}
pub(super) struct Records {
    pub path: PathBuf,
    pub cancel: CancellationToken,
    output: BufWriter<File>,
    pub labels: Vec<Label>,
    ids: BTreeMap<Label, u32>,
    pub revisions: Vec<[u32; 2]>,
    pub bytes_left: Rc<Cell<u64>>,
    heap_used: usize,
    sequence: u64,
    pub skipped: u64,
    sorted: BTreeMap<Order, PathBuf>,
}
impl Records {
    #[cfg(test)]
    pub fn create(work: &Path) -> io::Result<Self> {
        Self::create_with_cancel(work, &CancellationToken::new())
    }
    pub fn create_with_cancel(work: &Path, cancel: &CancellationToken) -> io::Result<Self> {
        let path = work.join("ranges.bin");
        let output = BufWriter::new(
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)?,
        );
        Ok(Self {
            path,
            cancel: cancel.clone(),
            output,
            labels: Vec::new(),
            ids: BTreeMap::new(),
            revisions: Vec::new(),
            bytes_left: Rc::new(Cell::new(SCRATCH)),
            heap_used: 0,
            sequence: 0,
            skipped: 0,
            sorted: BTreeMap::new(),
        })
    }
    pub fn label(&mut self, label: Label) -> io::Result<u32> {
        if let Some(id) = self.ids.get(&label) {
            return Ok(*id);
        }
        let len = match &label {
            Label::Asn(_, s) | Label::Country(s) => s.len(),
        };
        if len > MAX_RECORD || self.heap_used.saturating_add(4 * len + 512) > HEAP {
            return Err(super::invalid("provider dictionary limit"));
        }
        self.heap_used += 4 * len + 512;
        let id = u32::try_from(self.labels.len())
            .map_err(|_| super::invalid("provider dictionary IDs exhausted"))?;
        self.ids.insert(label.clone(), id);
        self.labels.push(label);
        self.revisions.push([0; 2]);
        Ok(id)
    }
    pub fn dictionary_charge(&mut self, bytes: usize) -> io::Result<()> {
        if self.heap_used.saturating_add(bytes) > HEAP {
            return Err(super::invalid("provider dictionary limit"));
        }
        self.heap_used += bytes;
        Ok(())
    }
    pub fn dictionary_release(&mut self, bytes: usize) {
        self.heap_used -= bytes;
    }
    pub fn replace(&mut self, id: u32, family: Family) -> io::Result<()> {
        let family = usize::from(family == Family::Ipv6);
        self.revisions[id as usize][family] = self.revisions[id as usize][family]
            .checked_add(1)
            .ok_or_else(|| super::invalid("provider member revision overflow"))?;
        Ok(())
    }
    pub fn emit(
        &mut self,
        family: Family,
        from: u128,
        to: u128,
        id: u32,
        prefix: u8,
    ) -> io::Result<()> {
        if from > to {
            return Err(super::invalid("reversed provider range"));
        }
        self.charge(WIDTH as u64)?;
        let row = Row {
            family: match family {
                Family::Ipv4 => 4,
                Family::Ipv6 => 6,
                Family::Both => return Err(super::invalid("range requires one family")),
            },
            prefix,
            from,
            to,
            label: id,
            sequence: self.sequence,
            revision: self.revisions[id as usize][usize::from(family == Family::Ipv6)],
        };
        self.sequence += 1;
        self.output.write_all(&row.bytes())
    }
    fn checkpoint(&self) -> io::Result<()> {
        if self.cancel.is_cancelled() {
            return Err(io::Error::other("provider sort cancelled"));
        }
        Ok(())
    }
    pub fn charge(&mut self, bytes: u64) -> io::Result<()> {
        self.checkpoint()?;
        self.bytes_left.set(
            self.bytes_left
                .get()
                .checked_sub(bytes)
                .ok_or_else(|| super::invalid("provider temporary-data limit"))?,
        );
        Ok(())
    }
    pub fn release_index(&mut self) {
        self.ids.clear();
    }
    pub fn finish(&mut self) -> io::Result<()> {
        self.output.flush()?;
        self.output.get_ref().sync_all()
    }
    pub fn open(&mut self) -> io::Result<BufReader<File>> {
        self.finish()?;
        Ok(BufReader::new(File::open(&self.path)?))
    }
}
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Order {
    Address,
    Caida,
}
fn cmp(a: &Row, b: &Row, order: Order) -> std::cmp::Ordering {
    a.family.cmp(&b.family).then_with(|| match order {
        Order::Address => (a.from, a.to, a.sequence).cmp(&(b.from, b.to, b.sequence)),
        Order::Caida => a
            .prefix
            .cmp(&b.prefix)
            .then_with(|| b.sequence.cmp(&a.sequence)),
    })
}
/// Fixed-size sorted runs and bounded fan-in keep range count off the heap.
pub(super) fn sort(records: &mut Records, work: &Path, order: Order) -> io::Result<PathBuf> {
    if let Some(path) = records.sorted.get(&order) {
        return Ok(path.clone());
    }
    let mut source = records.open()?;
    let mut paths = Vec::new();
    let mut serial = if order == Order::Address {
        0usize
    } else {
        1usize
    };
    loop {
        let capacity = (fs::metadata(&records.path)?.len() / WIDTH as u64)
            .min((HEAP / std::mem::size_of::<Row>()) as u64)
            .max(1) as usize;
        let mut chunk = Vec::with_capacity(capacity);
        while chunk.len() < chunk.capacity() {
            records.checkpoint()?;
            match Row::read(&mut source)? {
                Some(r) => chunk.push(r),
                None => break,
            }
        }
        if chunk.is_empty() {
            break;
        }
        chunk.sort_unstable_by(|a, b| cmp(a, b, order));
        let path = work.join(format!("sort-{serial}.bin"));
        serial += 2;
        let mut out = BufWriter::new(
            OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&path)?,
        );
        records.charge((chunk.len() * WIDTH) as u64)?;
        for row in chunk {
            records.checkpoint()?;
            out.write_all(&row.bytes())?
        }
        out.flush()?;
        paths.push(path);
    }
    if paths.is_empty() {
        return Ok(records.path.clone());
    }
    while paths.len() > 1 {
        let mut next = Vec::new();
        for group in paths.chunks(16) {
            if group.len() == 1 {
                next.push(group[0].clone());
                continue;
            }
            let dest = work.join(format!("sort-{serial}.bin"));
            serial += 2;
            let mut out = BufWriter::new(
                OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&dest)?,
            );
            let mut inputs = group
                .iter()
                .map(|p| File::open(p).map(BufReader::new))
                .collect::<io::Result<Vec<_>>>()?;
            let mut heads = inputs
                .iter_mut()
                .map(Row::read)
                .collect::<io::Result<Vec<_>>>()?;
            while let Some(i) = (0..heads.len())
                .filter(|&i| heads[i].is_some())
                .min_by(|&a, &b| {
                    cmp(
                        heads[a].as_ref().unwrap(),
                        heads[b].as_ref().unwrap(),
                        order,
                    )
                })
            {
                records.charge(WIDTH as u64)?;
                out.write_all(&heads[i].take().unwrap().bytes())?;
                heads[i] = Row::read(&mut inputs[i])?;
            }
            out.flush()?;
            drop(out);
            drop(inputs);
            for p in group {
                let size = fs::metadata(p)?.len();
                fs::remove_file(p)?;
                records.bytes_left.set(records.bytes_left.get() + size);
            }
            next.push(dest);
        }
        paths = next;
    }
    let path = paths.remove(0);
    records.sorted.insert(order, path.clone());
    Ok(path)
}
