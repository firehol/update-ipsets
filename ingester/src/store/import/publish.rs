use super::*;
fn direct(path: &Path, tag: ValueTag, rows: &[Span], meta: &[u8]) -> io::Result<()> {
    sdk::check(private_build::direct_v4(
        path,
        tag,
        4,
        meta,
        &mut Batch::new(rows, |(a, b, value)| DirectRange {
            from: Ipv4Key(a),
            to: Ipv4Key(b),
            value,
        }),
        &sdk::immutable_budget(),
        &sdk::cancellation(),
    ))?;
    sdk::mark_import_live(path)?;
    let mut reader = sdk::reader(path)?;
    if sdk::check(reader.metadata_json())?.as_deref() != Some(meta) {
        return Err(bad());
    }
    {
        let mut source = sdk::check(reader.direct_range_source_v4())?;
        let mut expected = rows.iter();
        while let Some(batch) = sdk::check(source.next_batch())? {
            for r in batch {
                if expected.next() != Some(&(r.from.0, r.to.0, r.value)) {
                    return Err(bad());
                }
            }
        }
        if expected.next().is_some() {
            return Err(bad());
        }
    }
    sdk::close_reader(&mut reader)
}
struct Batch<'a, T> {
    rows: &'a [Span],
    buffer: Vec<T>,
    convert: fn(Span) -> T,
}
impl<'a, T> Batch<'a, T> {
    fn new(rows: &'a [Span], convert: fn(Span) -> T) -> Self {
        Self {
            rows,
            buffer: Vec::with_capacity(1024),
            convert,
        }
    }
}
impl<T: Copy> RangeSource<T> for Batch<'_, T> {
    fn next_batch(&mut self) -> iprange_livedb::Result<Option<&[T]>> {
        if self.rows.is_empty() {
            return Ok(None);
        }
        let (batch, tail) = self.rows.split_at(self.rows.len().min(1024));
        self.rows = tail;
        self.buffer.clear();
        self.buffer.extend(batch.iter().copied().map(self.convert));
        Ok(Some(&self.buffer))
    }
}
pub(super) fn current(p: &Paths, current: &[Span], bytes: &[u8]) -> io::Result<()> {
    sdk::check(private_build::feed_v4(
        &p.current,
        sdk::tag(b"membership"),
        p.feed,
        bytes,
        &mut Batch::new(current, |(a, b, _)| AddressRange {
            from: Ipv4Key(a),
            to: Ipv4Key(b),
        }),
        &sdk::immutable_budget(),
        &sdk::cancellation(),
    ))?;
    {
        let reader = sdk::check(ImmutableReader::open(&p.current))?;
        if sdk::check(reader.metadata_json())?.as_deref() != Some(bytes) {
            return Err(bad());
        }
        let mut source = sdk::check(reader.named_feed_source_v4(p.feed.as_str()))?;
        let mut expected = current.iter();
        while let Some(batch) = sdk::check(source.next_batch())? {
            for r in batch {
                if expected.next().map(|&(a, b, _)| (a, b)) != Some((r.from.0, r.to.0)) {
                    return Err(bad());
                }
            }
        }
        if expected.next().is_some() {
            return Err(bad());
        }
    }
    Ok(())
}

pub(super) fn history(
    p: &Paths,
    state: &FeedState,
    first: Vec<Span>,
    recent: &[Span],
    bytes: &[u8],
) -> io::Result<()> {
    direct(&p.first, ValueTag::FIRST_SEEN, &first, bytes)?;
    drop(first);
    if state.parent.is_none() && !state.history.is_empty() {
        direct(&p.recent, sdk::tag(b"removed_at"), recent, bytes)?
    }
    private_json(&p.dir.join("metadata.json"), state)
}

pub(super) fn central(root: &Root, report: &report::Index, total: usize) -> io::Result<()> {
    if total == 0 {
        return Ok(());
    }
    let path = root.path().join("data/central/ipv4.v4");
    let mut ids = BTreeMap::new();
    let mut readers = Vec::new();
    for name in report.keys() {
        let feed = sdk::check(FeedName::new(name))?;
        if let Some(state) = state(root, feed)? {
            ids.insert(name, Identity::from_state(feed, &state));
            readers.push(sdk::check(ImmutableReader::open(
                root.path()
                    .join("data/feeds")
                    .join(feed.as_str())
                    .join(state.current_file()),
            ))?);
        }
    }
    if readers.len() != total {
        return Err(bad());
    }
    let metadata = serde_json::to_vec(&ids).map_err(io::Error::other)?;
    bulk(&path, &readers, &metadata)?;
    drop(readers);
    sdk::mark_import_live(&path)?;
    let mut reader = sdk::reader(&path)?;
    if sdk::check(reader.metadata_json())? != Some(metadata) {
        return Err(bad());
    }
    for name in ids.keys() {
        if sdk::check(reader.lookup_feed(name))?.is_none() {
            return Err(bad());
        }
    }
    sdk::close_reader(&mut reader)
}

fn bulk(path: &Path, readers: &[ImmutableReader], metadata: &[u8]) -> io::Result<()> {
    let cancel = sdk::cancellation();
    let scopes = readers
        .iter()
        .map(|r| {
            sdk::check(sdk::check(r.membership_query())?.all_feeds(
                MembershipQueryBudget {
                    max_heap_bytes: 8 * 1024 * 1024,
                },
                &cancel,
            ))
        })
        .collect::<io::Result<Vec<_>>>()?;
    let refs = scopes.iter().collect::<Vec<_>>();
    let algebra = sdk::check(MembershipAlgebra::new(
        &refs,
        MembershipAlgebraBudget {
            max_heap_bytes: 64 * 1024 * 1024,
            max_sources: sdk::check(refs.len().try_into())?,
        },
        &cancel,
    ))?;
    sdk::check(algebra.build_private_union(
        path,
        sdk::tag(b"membership"),
        4,
        metadata,
        AlgebraOutputBudget {
            max_output_pages: 262144,
            max_open_files: 4,
        },
        &cancel,
    ))
}
