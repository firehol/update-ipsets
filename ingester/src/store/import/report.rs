//! Keep only a per-feed index while building the central database.
use super::*;
use std::os::unix::fs::FileExt;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Mutex,
};

pub(super) struct Entry {
    start: u64,
    len: usize,
    digest: [u8; 32],
}
pub(super) type Index = BTreeMap<String, Entry>;

pub(super) struct Spool(Mutex<(File, u64)>);

impl Spool {
    pub(super) fn new(root: &Root) -> io::Result<Self> {
        // Unlink only our freshly created scratch file. It cannot survive a
        // process exit or appear in an otherwise complete root.
        let path = root.path().join("spool/import.audit");
        let file = File::create_new(&path)?;
        fs::remove_file(path)?;
        Ok(Self(Mutex::new((file, 0))))
    }

    pub(super) fn append(&self, family: Report) -> io::Result<Index> {
        let mut entries = Index::new();
        for (name, audit) in family {
            let bytes = serde_json::to_vec(&audit).map_err(io::Error::other)?;
            drop(audit);
            let digest = Sha256::digest(&bytes).into();
            let mut spool = self.0.lock().map_err(|_| bad())?;
            let start = spool.1;
            spool.0.write_all(&bytes)?;
            spool.1 += bytes.len() as u64;
            entries.insert(
                name,
                Entry {
                    start,
                    len: bytes.len(),
                    digest,
                },
            );
        }
        Ok(entries)
    }

    pub(super) fn finish(self, root: &Root, index: &mut Index) -> io::Result<File> {
        let (scratch, _) = self.0.into_inner().map_err(|_| bad())?;
        let mut file = File::create_new(root.path().join("import.json"))?;
        file.write_all(b"{")?;
        let mut offset = 1;
        for (i, (name, entry)) in index.iter_mut().enumerate() {
            let mut key = Vec::new();
            if i != 0 {
                key.push(b',');
            }
            serde_json::to_writer(&mut key, name).map_err(io::Error::other)?;
            key.push(b':');
            file.write_all(&key)?;
            offset += key.len() as u64;
            let bytes = entry.read(&scratch)?;
            file.write_all(&bytes)?;
            entry.start = offset;
            offset += bytes.len() as u64;
        }
        file.write_all(b"}")?;
        file.sync_all()?;
        Ok(file)
    }
}

impl Entry {
    fn read(&self, file: &File) -> io::Result<Vec<u8>> {
        let mut bytes = vec![0; self.len];
        file.read_exact_at(&mut bytes, self.start)?;
        if <[u8; 32]>::from(Sha256::digest(&bytes)) != self.digest {
            return Err(io::Error::other("import audit checksum mismatch"));
        }
        Ok(bytes)
    }
}

// Verify large histories first to avoid leaving one worker with the entire tail.
pub(super) fn verify(base: &Path, file: &File, index: &Index) -> io::Result<()> {
    #[derive(Deserialize)]
    struct Sources {
        source: BTreeMap<String, String>,
    }
    let mut entries: Vec<_> = index.values().collect();
    entries.sort_unstable_by_key(|e| std::cmp::Reverse(e.len));
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        let mut workers = Vec::new();
        for _ in 0..entries.len().min(4) {
            workers.push(std::thread::Builder::new().spawn_scoped(
                scope,
                || -> io::Result<()> {
                    let mut scratch = [0; 65536];
                    while let Some(entry) = entries.get(next.fetch_add(1, Ordering::Relaxed)) {
                        // Verify against the original in-memory digest before using paths.
                        let sources: Sources =
                            serde_json::from_slice(&entry.read(file)?).map_err(io::Error::other)?;
                        for (path, hash) in sources.source {
                            if ledger::digest_with_buffer(&base.join(path), &mut scratch)?.1 != hash
                            {
                                return Err(io::Error::other(
                                    "legacy source changed during import",
                                ));
                            }
                        }
                    }
                    Ok(())
                },
            )?);
        }
        for worker in workers {
            worker
                .join()
                .map_err(|_| io::Error::other("verification worker failed"))??;
        }
        Ok(())
    })
}

#[test]
fn report_guards_scratch_final_bytes_and_source_contents() {
    let dir = crate::store::tests::Fixture::new();
    let root = Root::open(&dir.0).unwrap();
    let path = dir.0.join("original");
    fs::write(&path, "original").unwrap();
    let mut audit = Audit::default();
    read(&dir.0, &path, &mut audit).unwrap();
    let report = Report::from([("feed".into(), audit)]);
    let expected = serde_json::to_vec(&report).unwrap();
    let spool = Spool::new(&root).unwrap();
    let mut index = spool.append(report).unwrap();
    let file = spool.finish(&root, &mut index).unwrap();
    assert_eq!(fs::read(dir.0.join("import.json")).unwrap(), expected);
    verify(&dir.0, &file, &index).unwrap();
    fs::write(path, "modified").unwrap();
    assert!(verify(&dir.0, &file, &index)
        .unwrap_err()
        .to_string()
        .contains("source changed"));
    file.write_all_at(b" ", index["feed"].start).unwrap();
    assert!(verify(&dir.0, &file, &index)
        .unwrap_err()
        .to_string()
        .contains("checksum"));
    let spool = Spool::new(&root).unwrap();
    let index = spool
        .append(Report::from([("feed".into(), Audit::default())]))
        .unwrap();
    let scratch = spool.0.lock().unwrap();
    scratch.0.write_all_at(b" ", 0).unwrap();
    assert!(index["feed"].read(&scratch.0).is_err());
}
