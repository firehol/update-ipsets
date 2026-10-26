use super::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{BufReader, Cursor},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex,
    },
};
#[derive(Default)]
struct FakeDns {
    pending: Vec<String>,
    max: Arc<AtomicUsize>,
}
impl Resolve for FakeDns {
    fn request(&mut self, host: &str) -> bool {
        self.pending.push(host.into());
        self.max.fetch_max(self.pending.len(), Ordering::Relaxed);
        true
    }
    fn drain(&mut self) -> Vec<Result<Vec<u32>, ()>> {
        self.pending
            .drain(..)
            .map(|host| {
                if host == "good.test" {
                    Ok(vec![0xc0000201, 0xc0000202])
                } else if host == "empty.test" {
                    Ok(Vec::new())
                } else {
                    Err(())
                }
            })
            .collect()
    }
}
fn step(name: &str) -> ProcessorStep {
    ProcessorStep {
        name: name.into(),
        args: BTreeMap::new(),
    }
}
fn run(input: &[u8], steps: &[ProcessorStep]) -> (Vec<(u32, u32)>, Counts, Vec<u8>) {
    let mut log = Vec::new();
    let mut parser = Parser::with_resolver(
        BufReader::with_capacity(7, Cursor::new(input)),
        steps,
        FeedName::new("test").unwrap(),
        &mut log,
        Box::<FakeDns>::default(),
    )
    .unwrap();
    let ranges = parser
        .by_ref()
        .map(|r| {
            let r = r.unwrap();
            (r.from, r.to)
        })
        .collect();
    let counts = parser.counts().clone();
    drop(parser);
    (ranges, counts, log)
}
#[test]
fn invalid_lines_do_not_discard_valid_addresses() {
    let (ranges, c, _) = run(
        b"192.0.2.1\n!bad\n192.0.2.3 - 192.0.2.2\n192.0.2.4 -\n999.1.1.1\n",
        &[],
    );
    assert_eq!(
        ranges,
        [
            (0xc0000201, 0xc0000201),
            (0xc0000202, 0xc0000203),
            (0xc0000204, 0xc0000204)
        ]
    );
    assert_eq!(c.invalid_lines, 2);
    assert_eq!(c.warnings, 1);
}
#[test]
fn boundaries_and_nul_drain_whole_physical_line() {
    let mut input = b"192.0.2.1".to_vec();
    input.resize(1023, b' ');
    input.push(b'\n');
    input.extend(b"192.0.2.99\0");
    input.extend(vec![b'x'; 4096]);
    input.extend(b"\n192.0.2.2\0 ignored\n192.0.2.3");
    let (ranges, c, _) = run(&input, &[]);
    assert_eq!(
        ranges,
        [
            (0xc0000201, 0xc0000201),
            (0xc0000202, 0xc0000202),
            (0xc0000203, 0xc0000203)
        ]
    );
    assert_eq!(c.lines, 4);
    assert_eq!(c.overlong_lines, 1);
}
#[test]
fn shared_numeric_and_ipv6_rules() {
    let (ranges,c,_)=run(b"192.0.2.33/24\n0300.0.2.1\n192.2\n192.0.2.5/255.255.255.255\n::ffff:192.0.2.6\n2001:db8::1\n",&[]);
    assert_eq!(
        ranges,
        [
            (0xc0000200, 0xc00002ff),
            (0xc0000201, 0xc0000201),
            (0xc0000002, 0xc0000002),
            (0xc0000205, 0xc0000205),
            (0xc0000206, 0xc0000206)
        ]
    );
    assert_eq!(c.ipv6_dropped, 1);
    assert_eq!(c.invalid_lines, 0);
}
#[test]
fn extractors_handle_headers_comments_bom_and_crlf() {
    let (ranges,_,_)=run(b"\xef\xbb\xbf# header\r\nstart end prefix count\r\n192.0.2.0 192.0.2.255 24 9 # x\r\nshort\r\n",&[step("dshield_format")]);
    assert_eq!(ranges, [(0xc0000200, 0xc00002ff)]);
    let (ranges, _, _) = run(
        "\u{feff} 192.0.2.1\u{2003}# x\r\n192.0.2.2\r\n".as_bytes(),
        &[step("remove_comments")],
    );
    assert_eq!(ranges.len(), 2);
    assert!(Pipeline::new(&[step("not_supported")]).is_err());
}
#[test]
fn dns_memory_is_batched_and_failures_are_counted() {
    let input = "good.test\nbad.test\n".repeat(400);
    let max = Arc::new(AtomicUsize::new(0));
    let mut parser = Parser::with_resolver(
        Cursor::new(input),
        &[],
        FeedName::new("test").unwrap(),
        Vec::new(),
        Box::new(FakeDns {
            max: max.clone(),
            ..Default::default()
        }),
    )
    .unwrap();
    let ranges = parser.by_ref().collect::<io::Result<Vec<_>>>().unwrap();
    assert_eq!(ranges.len(), 800);
    assert_eq!(parser.counts().dns_failed, 400);
    assert_eq!(parser.counts().dns_requests, 800);
    assert_eq!(max.load(Ordering::Relaxed), DNS_BATCH);
    assert_eq!(parser.counts().diagnostics, DIAGNOSTICS);
}
#[test]
fn detailed_diagnostics_are_capped_and_do_not_echo_input() {
    let (_, counts, log) = run(&b"!secret-marker\n".repeat(50), &[]);
    assert_eq!(counts.invalid_lines, 50);
    assert_eq!(counts.diagnostics, 10);
    assert_eq!(log.iter().filter(|&&b| b == b'\n').count(), 10);
    assert!(!String::from_utf8(log).unwrap().contains("secret-marker"));
}
#[test]
fn input_errors_are_not_treated_as_end_of_feed() {
    struct Broken;
    impl io::Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("fixture"))
        }
    }
    impl BufRead for Broken {
        fn fill_buf(&mut self) -> io::Result<&[u8]> {
            Err(io::Error::other("fixture"))
        }
        fn consume(&mut self, _: usize) {}
    }
    let mut parser = Parser::with_resolver(
        Broken,
        &[],
        FeedName::new("test").unwrap(),
        Vec::new(),
        Box::<FakeDns>::default(),
    )
    .unwrap();
    assert!(parser.next().unwrap().is_err());
    assert!(parser.next().is_none());
}
#[test]
fn c_oracle_matches_valid_numeric_fixture() {
    use std::process::{Command, Stdio};
    let input = b"192.0.2.33/24\n192.0.3.4 - 192.0.3.1\n0300.0.4.1\n";
    let mut child = Command::new(
        std::env::var_os("IPRANGE_REFERENCE").unwrap_or_else(|| "/usr/bin/iprange".into()),
    )
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let expand = |ranges: Vec<(u32, u32)>| {
        ranges
            .into_iter()
            .flat_map(|(lo, hi)| lo..=hi)
            .collect::<BTreeSet<_>>()
    };
    assert_eq!(expand(run(input, &[]).0), expand(run(&out.stdout, &[]).0));
}
#[test]
fn broken_diagnostic_writer_is_nonfatal() {
    struct Broken(Mutex<()>);
    impl Write for Broken {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            let _guard = self.0.lock().unwrap();
            Err(io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let parser = Parser::with_resolver(
        Cursor::new(b"!bad\n192.0.2.1\n"),
        &[],
        FeedName::new("test").unwrap(),
        Broken(Mutex::new(())),
        Box::<FakeDns>::default(),
    )
    .unwrap();
    assert_eq!(parser.collect::<io::Result<Vec<_>>>().unwrap().len(), 1);
}

#[test]
fn empty_dns_result_is_counted_without_a_false_line_number() {
    let (ranges, counts, log) = run(b"empty.test\n192.0.2.1\n", &[]);
    assert_eq!(ranges.len(), 1);
    assert_eq!(counts.dns_failed, 1);
    let text = String::from_utf8(log).unwrap();
    assert!(text.contains("dns_failed"));
    assert!(!text.contains("line="));
}
