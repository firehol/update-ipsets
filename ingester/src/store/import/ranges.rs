use super::*;
// Store inclusive IPv4 endpoints in 12 bytes. Widen before stepping past an end.
pub(super) type Span = (u32, u32, u32);
pub(super) fn count(v: &[Span]) -> u64 {
    v.iter().map(|(a, b, _)| u64::from(b - a) + 1).sum()
}
fn push(out: &mut Vec<Span>, a: u64, b: u64, t: u32) {
    if t == 0 || a == b {
        return;
    }
    if let Some(last) = out.last_mut() {
        if u64::from(last.1) + 1 == a && last.2 == t {
            last.1 = (b - 1) as u32;
            return;
        }
    }
    out.push((a as u32, (b - 1) as u32, t))
}
pub(super) fn binary(bytes: &[u8], stamp: u32) -> io::Result<(Vec<Span>, u64)> {
    if bytes.is_empty() {
        return Ok((vec![], 0));
    }
    let mut parts = bytes.splitn(8, |b| *b == b'\n');
    let mut field = |prefix: &str| -> io::Result<&str> {
        std::str::from_utf8(parts.next().ok_or_else(bad)?)
            .map_err(|_| bad())?
            .strip_prefix(prefix)
            .ok_or_else(bad)
    };
    for line in ["iprange binary format v1.0", "optimized", "record size 8"] {
        if !field(line)?.is_empty() {
            return Err(bad());
        }
    }
    let n: usize = number(field("records ")?)?;
    let length: usize = number(field("bytes ")?)?;
    let _: u64 = number(field("lines ")?)?;
    let unique: u64 = number(field("unique ips ")?)?;
    let data = parts.next().ok_or_else(bad)?;
    if length != data.len() || n.checked_mul(8).and_then(|v| v.checked_add(4)) != Some(length) {
        return Err(bad());
    }
    let word = match &data[..4] {
        [77, 60, 43, 26] => u32::from_le_bytes,
        [26, 43, 60, 77] => u32::from_be_bytes,
        _ => return Err(bad()),
    };
    let mut out = Vec::with_capacity(n);
    let mut addresses = 0;
    let mut end = 0;
    for pair in data[4..].chunks_exact(8) {
        let a = word(pair[..4].try_into().unwrap()) as u64;
        let b = word(pair[4..].try_into().unwrap()) as u64 + 1;
        if a < end || a >= b {
            return Err(bad());
        }
        addresses += b - a;
        end = b;
        push(&mut out, a, b, stamp);
    }
    if addresses != unique {
        return Err(bad());
    }
    Ok((out, addresses))
}
// Walk both sorted lists once, splitting only at a change in either value.
pub(super) fn combine(
    x: &[Span],
    y: &[Span],
    mut f: impl FnMut(u32, u32, u64) -> u32,
) -> Vec<Span> {
    let mut out = vec![];
    sweep(x, y, |pos, next, l, r| {
        push(&mut out, pos, next, f(l, r, next - pos))
    });
    out
}

pub(super) fn coverage_difference(x: &[Span], y: &[Span]) -> u64 {
    let mut diff = 0;
    sweep(x, y, |pos, next, l, r| {
        if (l == 0) != (r == 0) {
            diff += next - pos;
        }
    });
    diff
}

fn sweep(mut x: &[Span], mut y: &[Span], mut visit: impl FnMut(u64, u64, u32, u32)) {
    fn step(s: &mut &[Span], p: u64) -> (u64, u32) {
        while s.first().is_some_and(|r| u64::from(r.1) < p) {
            *s = &s[1..]
        }
        match s.first() {
            Some(&(a, _, _)) if u64::from(a) > p => (u64::from(a), 0),
            Some(&(_, b, v)) => (u64::from(b) + 1, v),
            None => (u64::MAX, 0),
        }
    }
    let mut pos = 0;
    loop {
        let (a, l) = step(&mut x, pos);
        let (b, r) = step(&mut y, pos);
        let next = a.min(b);
        if next == u64::MAX {
            break;
        }
        visit(pos, next, l, r);
        pos = next
    }
}
const CHUNK: usize = 1 << 20;

// Separate inclusive endpoints keep each event at eight bytes. Widen only
// when advancing past an end, including the final IPv4 address.
#[derive(Default)]
pub(super) struct Cohorts {
    starts: Vec<(u32, u32)>,
    ends: Vec<(u32, u32)>,
    pending: [Option<Summary>; 3],
    merged: Summary,
}

#[derive(Default)]
struct Summary {
    first: Vec<Span>,
    repeated: Vec<Span>,
}

impl Cohorts {
    pub(super) fn add_sorted(&mut self, group: Vec<Span>) {
        // Binary decoding already validated ordering and coalesced neighbors.
        if group.len() < CHUNK / 32 {
            self.add(&group);
            return;
        }
        let mut batch = Summary {
            first: group,
            repeated: Vec::new(),
        };
        // Pair adjacent sorted runs before touching the full history. Keep
        // at most seven runs pending and never queue a very large input.
        if batch.first.len() < CHUNK / 2 {
            for slot in &mut self.pending {
                if batch.first.len() + batch.repeated.len() >= CHUNK / 2 {
                    break;
                }
                let Some(mut left) = slot.take() else {
                    *slot = Some(batch);
                    return;
                };
                left.merge(batch);
                batch = left;
            }
        }
        self.merged.merge(batch);
    }

    pub(super) fn add(&mut self, group: &[Span]) {
        for &(a, b, t) in group {
            self.starts.push((a, t));
            self.ends.push((b, t));
            if self.starts.len() == CHUNK {
                self.flush();
            }
        }
    }

    pub(super) fn finish(mut self) -> (Vec<Span>, u64) {
        self.flush();
        let mut tail = Summary::default();
        for batch in self.pending.into_iter().flatten() {
            tail.merge(batch);
        }
        self.merged.merge(tail);
        (self.merged.first, count(&self.merged.repeated))
    }

    pub(super) fn flush(&mut self) {
        if self.starts.is_empty() {
            return;
        }
        let mut starts = std::mem::take(&mut self.starts);
        let mut ends = std::mem::take(&mut self.ends);
        starts.sort_unstable();
        ends.sort_unstable();
        let mut starts = starts.into_iter().peekable();
        let mut ends = ends.into_iter().peekable();
        let mut repeated = vec![];
        let mut active = BTreeMap::<u32, usize>::new();
        let mut out = vec![];
        let mut prev = 0;
        let mut depth = 0;
        while let Some(&(end, _)) = ends.peek() {
            // End events at the same boundary precede new starts.
            let start = starts.peek().is_some_and(|&(a, _)| a <= end);
            let (p, t) = if start {
                let (a, t) = starts.next().unwrap();
                (u64::from(a), t)
            } else {
                let (b, t) = ends.next().unwrap();
                (u64::from(b) + 1, t)
            };
            if depth > 1 {
                push(&mut repeated, prev, p, 1)
            }
            if let Some((&v, _)) = active.first_key_value() {
                push(&mut out, prev, p, v)
            }
            if start {
                *active.entry(t).or_default() += 1;
                depth += 1
            } else {
                let n = active.get_mut(&t).unwrap();
                *n -= 1;
                if *n == 0 {
                    active.remove(&t);
                }
                depth -= 1
            }
            prev = p;
        }
        drop(starts);
        drop(ends);
        self.merged.merge(Summary {
            first: out,
            repeated,
        });
    }
}

impl Summary {
    fn merge(&mut self, other: Self) {
        if other.first.is_empty() {
            return;
        }
        if self.first.is_empty() {
            *self = other;
            return;
        }
        let mut shared = vec![];
        let mut first = Vec::with_capacity(self.first.len().max(other.first.len()));
        let mut left = self.first.iter().copied();
        let mut right = other.first.iter().copied();
        let mut x = left.next();
        let mut y = right.next();
        while let (Some((a, b, t)), Some((c, d, u))) = (x, y) {
            if b < c {
                push(&mut first, a.into(), u64::from(b) + 1, t);
                x = left.next();
            } else if d < a {
                push(&mut first, c.into(), u64::from(d) + 1, u);
                y = right.next();
            } else {
                let start = u64::from(a.max(c));
                let end = b.min(d);
                push(
                    &mut first,
                    a.min(c).into(),
                    start,
                    if a < c { t } else { u },
                );
                push(&mut first, start, u64::from(end) + 1, t.min(u));
                push(&mut shared, start, u64::from(end) + 1, 1);
                x = if b == end {
                    left.next()
                } else {
                    Some((end + 1, b, t))
                };
                y = if d == end {
                    right.next()
                } else {
                    Some((end + 1, d, u))
                };
            }
        }
        for (a, b, t) in x.into_iter().chain(left).chain(y).chain(right) {
            push(&mut first, a.into(), u64::from(b) + 1, t);
        }
        self.first = first;
        drop(other.first);
        // An address repeats within one input or at their intersection.
        for spans in [other.repeated, shared] {
            if self.repeated.is_empty() {
                self.repeated = spans;
            } else if !spans.is_empty() {
                let mut merged: Vec<Span> =
                    Vec::with_capacity(self.repeated.len().max(spans.len()));
                let mut left = self.repeated.iter().peekable();
                let mut right = spans.iter().peekable();
                while left.peek().is_some() || right.peek().is_some() {
                    let &(a, b, _) = if right.peek().is_none()
                        || (left.peek().is_some() && left.peek() <= right.peek())
                    {
                        left.next().unwrap()
                    } else {
                        right.next().unwrap()
                    };
                    if let Some(last) = merged.last_mut() {
                        if a <= last.1.saturating_add(1) {
                            last.1 = last.1.max(b);
                            continue;
                        }
                    }
                    merged.push((a, b, 1));
                }
                self.repeated = merged;
            }
        }
    }
}

#[test]
fn repeated_ranges_across_chunks_count_once_including_last_address() {
    let end = u32::MAX;
    let mut cohorts = Cohorts::default();
    cohorts.add(&[(0, 2, 10), (1, 3, 10), (end, end, 99)]);
    cohorts.flush();
    cohorts.add(&[(2, 4, 5), (end, end, 90)]);
    cohorts.flush();
    cohorts.add(&[(1, 1, 11), (end, end, 100)]);
    assert_eq!(
        cohorts.finish(),
        (vec![(0, 1, 10), (2, 4, 5), (end, end, 90)], 4)
    );
    assert_eq!(count(&[(0, end, 1)]), 1u64 << 32);
}

#[test]
fn sorted_cohort_merges_with_pending_events_at_full_width() {
    let mut cohorts = Cohorts::default();
    let end = u32::MAX;
    cohorts.add(&[(0, 0, 3), (1, 1, 3), (end, end, end)]);
    let mut group = (0..CHUNK / 2)
        .map(|n| (n as u32 * 2, n as u32 * 2, end))
        .collect::<Vec<_>>();
    group.push((end, end, 2));
    cohorts.add_sorted(group);
    cohorts.add(&[(0, 0, 1), (end - 1, end - 1, 2)]);
    let (first, overlap) = cohorts.finish();
    assert_eq!(overlap, 2);
    assert_eq!(&first[..3], &[(0, 0, 1), (1, 1, 3), (2, 2, end)]);
    assert_eq!(first.last(), Some(&(end - 1, end, 2)));
    assert_eq!(count(&first), CHUNK as u64 / 2 + 3);
}

#[test]
fn coverage_ignores_dates_but_detects_equal_size_different_sets() {
    let end = u32::MAX;
    let full = [(0, end, 1)];
    assert_eq!(coverage_difference(&full, &[]), 1u64 << 32);
    assert_eq!(coverage_difference(&full, &[(0, 0, 2), (1, end, end)]), 0);
    assert_eq!(coverage_difference(&[(0, end - 1, 1)], &[(1, end, 1)]), 2);
}

#[test]
fn balanced_batches_match_event_sweep_with_pending_tail() {
    let mut sorted = Cohorts::default();
    let mut reference = Cohorts::default();
    for i in 0..13u32 {
        let mut group = (0..CHUNK / 32)
            .map(|j| {
                let a = j as u32 * 16 + (i * 7 + j as u32) % 10;
                (a, a + (j as u32 + i) % 5, u32::MAX - i)
            })
            .collect::<Vec<_>>();
        group.push((u32::MAX - i, u32::MAX, 20 - i));
        reference.add(&group);
        sorted.add_sorted(group);
    }
    let small = [(0, 100, 1), (u32::MAX, u32::MAX, 1)];
    reference.add(&small);
    sorted.add(&small);
    assert_eq!(sorted.finish(), reference.finish());
}
