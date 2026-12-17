//! Derived artifact sets use the same SDK and inbox protocol as ordinary feeds.
mod parse;
use super::sdk;
use crate::{
    fetch::{Fetcher, Outcome, Receipt},
    layout::{self, Root},
};
use iprange_livedb::*;
use std::{
    fs::File,
    io::{self, BufReader, Read},
    net::Ipv4Addr,
    path::Path,
};

#[allow(clippy::too_many_arguments)]
pub(crate) fn accept(
    root: &mut Root,
    parent: FeedName,
    child: FeedName,
    raw: &Path,
    parts: &[String],
    previous: Option<&Receipt>,
    fetcher: &Fetcher,
    scheduled: bool,
) -> std::result::Result<Outcome, crate::acquire::Error> {
    let state = layout::directory(root.path(), "state")?;
    let artifacts = layout::directory(&state, "artifacts")?;
    let parent_dir = layout::directory(&artifacts, parent.as_str())?;
    let work = layout::directory(&parent_dir, "work")?;
    let cancel = sdk::cancellation();
    let includes = FeedName::new("include").expect("constant feed");
    let excludes = FeedName::new("exclude").expect("constant feed");
    let paths = [work.join("include.v4"), work.join("exclude.v4")];
    for (index, feed) in [includes, excludes].into_iter().enumerate() {
        sdk::recover_publication(&paths[index])?;
        let mut source = parse::Buildzone::new(BufReader::new(File::open(raw)?), parts, index == 1);
        let result = sdk::check(create_immutable_feed_v4(
            &paths[index],
            sdk::tag(b"artifact"),
            feed,
            None,
            policy(&paths[index])?,
            &mut source,
            &sdk::immutable_budget(),
            &cancel,
        ))?;
        if result.publication.publication != PublicationStatus::Published
            || result.cleanup_state() != publication::CleanupState::Clean
        {
            return Err(crate::acquire::Error::Artifact(io::Error::other(
                "artifact input publication requires recovery",
            )));
        }
        if !scheduled && index == 0 && source.warnings != 0 {
            crate::log::line(
                &mut io::stderr().lock(),
                format_args!(
                    "Artifact {}: {} malformed buildzone records skipped",
                    parent.as_str(),
                    source.warnings
                ),
            );
        }
    }
    let result_path = work.join("result.v4");
    sdk::recover_publication(&result_path)?;
    {
        let readers = [
            sdk::check(ImmutableReader::open(&paths[0]))?,
            sdk::check(ImmutableReader::open(&paths[1]))?,
        ];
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
        let refs: Vec<_> = scopes.iter().collect();
        let algebra = sdk::check(MembershipAlgebra::new(
            &refs,
            MembershipAlgebraBudget {
                max_heap_bytes: 48 * 1024 * 1024,
                max_sources: 2,
            },
            &cancel,
        ))?;
        let result = sdk::check(algebra.publish_set(
            &result_path,
            sdk::tag(b"artifact"),
            AlgebraSetOperation::Exclusion {
                included: FeedSelection::Named(&[includes]),
                excluded: FeedSelection::Named(&[excludes]),
            },
            AlgebraOutputMode::Flat(child),
            None,
            policy(&result_path)?,
            AlgebraOutputBudget {
                max_output_pages: 262144,
                max_open_files: 4,
            },
            &cancel,
        ))?;
        if result.publication.publication != PublicationStatus::Published
            || result.cleanup_state() != publication::CleanupState::Clean
        {
            return Err(crate::acquire::Error::Artifact(io::Error::other(
                "artifact result publication requires recovery",
            )));
        }
    }
    let reader = sdk::check(ImmutableReader::open(&result_path))?;
    let source = sdk::check(reader.named_feed_source_v4(child.as_str()))?;
    fetcher
        .accept(
            root,
            child,
            Text {
                source,
                pending: io::Cursor::new(Vec::new()),
            },
            previous,
        )
        .map_err(Into::into)
}
fn policy(path: &Path) -> io::Result<PublicationPolicy> {
    Ok(if path.try_exists()? {
        PublicationPolicy::ReplaceExisting
    } else {
        PublicationPolicy::FailIfExists
    })
}
struct Text<S> {
    source: S,
    pending: io::Cursor<Vec<u8>>,
}
impl<S: RangeSource<AddressRange<Ipv4Key>>> Read for Text<S> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() {
            return Ok(0);
        }
        loop {
            let n = self.pending.read(output)?;
            if n != 0 {
                return Ok(n);
            }
            let Some(batch) = sdk::check(self.source.next_batch())? else {
                return Ok(0);
            };
            let mut text = String::new();
            for range in batch {
                use std::fmt::Write;
                writeln!(
                    &mut text,
                    "{}-{}",
                    Ipv4Addr::from(range.from.0),
                    Ipv4Addr::from(range.to.0)
                )
                .expect("String write");
            }
            self.pending = io::Cursor::new(text.into_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{catalog::Source, store};
    #[test]
    #[ignore = "requires production Go oracle with artifact support"]
    fn production_artifact_parity() {
        use std::{
            io::Write,
            process::{Command, Stdio},
        };
        for (body, parts) in [
            (
                "0.0.0.0/0\n!0.0.0.0\n:17:\n!1.0.0.0/8\n:8:\n!2.0.0.0/8\n",
                vec!["auto_botnets"],
            ),
            ("!0.0.0.0/0\n:17:\n1.2.3.4\n", vec!["auto_botnets"]),
            (
                "$DATASET x custom\n1.2.3.4\n!1.2.3.4\n1.2.3.5/24\n:8:\n2.0.0.0/8\n",
                vec!["custom", "socks_proxies"],
            ),
            ("0.0.0.0/1\n128.0.0.0/1\n", vec![]),
            (
                "127.0.0.2\n@ignored\ninvalid\n:999:\n4.3.2.1\n1.2.3.4 :17:\n",
                vec!["unknown"],
            ),
        ] {
            let fixture = store::tests::Fixture::new();
            let mut root = Root::open(&fixture.0).unwrap();
            let raw = fixture.0.join("buildzone");
            std::fs::write(&raw, body).unwrap();
            let mut oracle =
                Command::new(std::env::var_os("INGESTER_PROCESSOR_ORACLE").expect("Go oracle"))
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .spawn()
                    .unwrap();
            let mut input = oracle.stdin.take().unwrap();
            serde_json::to_writer(
                &mut input,
                &serde_json::json!({"Input":body.as_bytes(), "ArtifactParts":parts}),
            )
            .unwrap();
            input.write_all(b"\n").unwrap();
            drop(input);
            let result = oracle.wait_with_output().unwrap();
            assert!(result.status.success());
            let reply: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
            assert_eq!(reply["Failed"], false);
            let bytes: Vec<u8> = reply["Output"]
                .as_array()
                .map(|a| a.iter().map(|v| v.as_u64().unwrap() as u8).collect())
                .unwrap_or_default();
            let mut expected: Vec<(u32, u32)> = Vec::new();
            for line in std::str::from_utf8(&bytes).unwrap().lines() {
                let (ip, prefix) = line.split_once('/').unwrap_or((line, "32"));
                let prefix: u32 = prefix.parse().unwrap();
                let mask = if prefix == 0 {
                    0
                } else {
                    u32::MAX << (32 - prefix)
                };
                let from = u32::from(ip.parse::<Ipv4Addr>().unwrap()) & mask;
                let to = from | !mask;
                if let Some(last) = expected.last_mut() {
                    if u64::from(last.1) + 1 >= u64::from(from) {
                        last.1 = last.1.max(to);
                        continue;
                    }
                }
                expected.push((from, to));
            }
            let parent = FeedName::new("parent").unwrap();
            let child = FeedName::new("child").unwrap();
            let parts: Vec<String> = parts.into_iter().map(str::to_owned).collect();
            let fetcher = Fetcher::for_source(&Source::default()).unwrap();
            accept(
                &mut root, parent, child, &raw, &parts, None, &fetcher, false,
            )
            .unwrap();
            let reader =
                ImmutableReader::open(root.path().join("state/artifacts/parent/work/result.v4"))
                    .unwrap();
            let mut source = reader.named_feed_source_v4("child").unwrap();
            let mut actual = Vec::new();
            while let Some(batch) = source.next_batch().unwrap() {
                actual.extend(batch.iter().map(|r| (r.from.0, r.to.0)));
            }
            assert_eq!(actual, expected, "parts={parts:?}");
        }
    }
    #[test]
    fn artifact_subtraction_reuses_work_and_accepts_through_inbox() {
        let fixture = store::tests::Fixture::new();
        let mut root = Root::open(&fixture.0).unwrap();
        let raw = fixture.0.join("buildzone");
        std::fs::write(
            &raw,
            b"0.0.0.0/0\n!0.0.0.0\n:17:\n!1.0.0.0/8\n:8:\n!2.0.0.0/8\n",
        )
        .unwrap();
        let parent = FeedName::new("parent").unwrap();
        let child = FeedName::new("child").unwrap();
        let parts = vec!["auto_botnets".into()];
        let source = Source {
            ipv: Some("ipv4".into()),
            ..Source::default()
        };
        let fetcher = Fetcher::for_source(&source).unwrap();
        assert!(matches!(
            accept(&mut root, parent, child, &raw, &parts, None, &fetcher, false).unwrap(),
            Outcome::Accepted { .. }
        ));
        let state = store::apply(&mut root, child, &source, &mut io::sink()).unwrap();
        assert_eq!(state.addresses, (1u64 << 32) - 1 - (1 << 24));
        assert_eq!(state.filtered.full_space, 0);
        assert_eq!(state.filtered.zero, 0);
        assert!(matches!(
            accept(
                &mut root,
                parent,
                child,
                &raw,
                &parts,
                Some(&state.receipt),
                &fetcher,
                false
            )
            .unwrap(),
            Outcome::Unchanged
        ));
        std::fs::write(&raw, b"!0.0.0.0/0\n:17:\n1.2.3.4\n").unwrap();
        let empty = FeedName::new("empty").unwrap();
        assert!(matches!(
            accept(&mut root, parent, empty, &raw, &parts, None, &fetcher, false).unwrap(),
            Outcome::Accepted { .. }
        ));
        let state = store::apply(&mut root, empty, &source, &mut io::sink()).unwrap();
        assert_eq!(state.addresses, 0);
    }
}
