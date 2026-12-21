use super::*;
use std::{
    net::{TcpListener, TcpStream},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    thread,
};

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "ingester-fetch-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn root(&self) -> Root {
        Root::open(&self.0).unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
struct Server {
    url: String,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}
impl Server {
    fn new(response: impl Fn(&str) -> Vec<u8> + Send + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        let worker = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !flag.load(Ordering::Relaxed) && Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream
                            .set_read_timeout(Some(Duration::from_secs(2)))
                            .unwrap();
                        stream
                            .set_write_timeout(Some(Duration::from_secs(2)))
                            .unwrap();
                        let request = read_request(&mut stream);
                        seen.lock().unwrap().push(request.clone());
                        let _ = stream.write_all(&response(&request));
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::park_timeout(Duration::from_millis(2))
                    }
                    Err(e) => panic!("fixture accept failed: {e}"),
                }
            }
        });
        Self {
            url,
            requests,
            stop,
            worker: Some(worker),
        }
    }
    fn fixed(status: u16, headers: &str, body: &[u8]) -> Self {
        let response = format!(
            "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n",
            body.len()
        )
        .into_bytes()
        .into_iter()
        .chain(body.iter().copied())
        .collect::<Vec<_>>();
        Self::new(move |_| response.clone())
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let worker = self.worker.take().unwrap();
        worker.thread().unpark();
        worker.join().unwrap();
    }
}
fn read_request(stream: &mut TcpStream) -> String {
    let mut request = Vec::new();
    let mut b = [0];
    while request.len() < 16384 {
        if stream.read(&mut b).unwrap_or(0) == 0 {
            break;
        }
        request.push(b[0]);
        if request.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    String::from_utf8(request).unwrap()
}
fn feed() -> FeedName {
    FeedName::new("test_feed").unwrap()
}
fn previous() -> Receipt {
    Receipt {
        hash: "old".into(),
        stamp: 100,
        fetched_at: 100,
        last_modified: Some(60),
    }
}
fn fetch(root: &mut Root, server: &Server, prev: Option<&Receipt>) -> Result<Outcome, Error> {
    Fetcher::new().fetch_inner(
        root,
        feed(),
        &server.url,
        Prior::matched(prev),
        || Ok(200),
        |_| Ok(()),
    )
}
#[test]
fn accepts_durable_pair_and_preserves_upstream_validator() {
    let f = Fixture::new();
    let mut root = f.root();
    let server = Server::fixed(
        200,
        "Last-Modified: Thu, 01 Jan 1970 00:00:50 GMT\r\n",
        b"192.0.2.1\n",
    );
    let Outcome::Accepted { inbox, receipt } =
        fetch(&mut root, &server, Some(&previous())).unwrap()
    else {
        panic!("not accepted")
    };
    assert_eq!(receipt.stamp, 101);
    assert_eq!(receipt.last_modified, Some(50));
    assert_eq!(receipt.fetched_at, 200);
    assert_eq!(fs::read(inbox.join("body")).unwrap(), b"192.0.2.1\n");
    let saved: Receipt =
        serde_json::from_reader(File::open(inbox.join("receipt.json")).unwrap()).unwrap();
    assert_eq!(saved, receipt);
    assert_eq!(
        receipt.hash,
        crate::hash::hex(&Sha256::digest(b"192.0.2.1\n"))
    );
    assert!(server.requests.lock().unwrap()[0]
        .to_lowercase()
        .contains("if-modified-since: thu, 01 jan 1970 00:01:00 gmt"));
    assert!(!f.0.join("spool/fetch/test_feed").exists());
    assert!(matches!(
        fetch(&mut root, &server, None),
        Err(Error::PendingInbox)
    ));
}
#[test]
fn timestamps_cover_clamping_deferral_and_overflow() {
    assert_eq!(select_stamp(50, Some(100), 200).unwrap(), Some(101));
    assert_eq!(select_stamp(500, Some(100), 200).unwrap(), Some(200));
    assert_eq!(select_stamp(120, Some(100), 200).unwrap(), Some(120));
    assert_eq!(select_stamp(120, Some(200), 200).unwrap(), None);
    assert_eq!(select_stamp(120, Some(300), 200).unwrap(), None);
    assert!(matches!(
        select_stamp(u64::MAX, None, u64::MAX),
        Err(Error::InvalidClock)
    ));
    let f = Fixture::new();
    let root = f.root();
    let p = Receipt {
        stamp: 200,
        ..previous()
    };
    assert!(matches!(
        Fetcher::new().fetch_inner(
            &root,
            feed(),
            "http://127.0.0.1:1",
            Prior::matched(Some(&p)),
            || Ok(200),
            |_| Ok(())
        ),
        Ok(Outcome::ClockDeferred { .. })
    ));
}
#[test]
fn fallback_time_future_header_and_clock_rollback() {
    for header in [
        "",
        "Last-Modified: invalid\r\n",
        "Last-Modified: Thu, 01 Jan 1970 00:08:20 GMT\r\n",
    ] {
        let f = Fixture::new();
        let mut root = f.root();
        let server = Server::fixed(200, header, b"x");
        let Outcome::Accepted { receipt, .. } = fetch(&mut root, &server, None).unwrap() else {
            panic!()
        };
        assert_eq!(receipt.stamp, 200);
    }
    let f = Fixture::new();
    let root = f.root();
    let server = Server::fixed(200, "", b"x");
    let mut times = [200, 90].into_iter();
    assert!(matches!(
        Fetcher::new().fetch_inner(
            &root,
            feed(),
            &server.url,
            Prior::matched(Some(&previous())),
            || Ok(times.next().unwrap()),
            |_| Ok(())
        ),
        Ok(Outcome::ClockDeferred { .. })
    ));
    assert!(!f.0.join("spool/inbox/test_feed").exists());
    assert!(!f.0.join("spool/fetch/test_feed").exists());
}
#[test]
fn unchanged_status_hash_and_http_failures() {
    for (status, expected) in [(304, 0), (206, 1), (503, 1)] {
        let f = Fixture::new();
        let mut root = f.root();
        let server = Server::fixed(status, "", b"");
        let result = fetch(&mut root, &server, Some(&previous()));
        if expected == 0 {
            assert_eq!(result.unwrap(), Outcome::Unchanged);
        } else {
            assert!(matches!(result, Err(Error::Http(code)) if code == status));
        }
        assert!(!f.0.join("spool/inbox/test_feed").exists());
    }
    let f = Fixture::new();
    let mut root = f.root();
    let server = Server::fixed(304, "", b"");
    assert!(matches!(
        fetch(&mut root, &server, None),
        Err(Error::UnexpectedNotModified)
    ));
    let server = Server::fixed(200, "", b"same");
    let p = Receipt {
        hash: crate::hash::hex(&Sha256::digest(b"same")),
        ..previous()
    };
    assert_eq!(
        fetch(&mut root, &server, Some(&p)).unwrap(),
        Outcome::Unchanged
    );
    assert!(!f.0.join("spool/fetch/test_feed").exists());
}
#[test]
fn size_boundary_and_truncated_body() {
    for size in [8, 9] {
        let f = Fixture::new();
        let root = f.root();
        let server = Server::fixed(200, "", &vec![b'x'; size]);
        let result = Fetcher::with_limits(8, TIMEOUT).fetch_inner(
            &root,
            feed(),
            &server.url,
            Prior::matched(None),
            || Ok(200),
            |_| Ok(()),
        );
        if size == 8 {
            assert!(matches!(result, Ok(Outcome::Accepted { .. })));
        } else {
            assert!(matches!(result, Err(Error::TooLarge)));
            assert!(!f.0.join("spool/fetch/test_feed").exists());
        }
    }
    let f = Fixture::new();
    let mut root = f.root();
    let server = Server::new(|_| {
        b"HTTP/1.1 200 OK\r\nContent-Length: 50\r\nConnection: close\r\n\r\nshort".to_vec()
    });
    assert!(matches!(
        fetch(&mut root, &server, None),
        Err(Error::Transport)
    ));
    assert!(!f.0.join("spool/inbox/test_feed").exists());
}
#[test]
fn redirect_limit_and_disallowed_scheme() {
    for redirects in [10, 11] {
        let f = Fixture::new();
        let mut root = f.root();
        let server = Server::new(move |request| {
            let path = request.split_whitespace().nth(1).unwrap();
            let n = path.trim_start_matches('/').parse::<u32>().unwrap_or(0);
            if n < redirects {
                format!("HTTP/1.1 302 Found\r\nLocation: /{}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",n+1).into_bytes()
            } else {
                b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\nConnection: close\r\n\r\nx".to_vec()
            }
        });
        let result = fetch(&mut root, &server, None);
        if redirects == 10 {
            assert!(matches!(result, Ok(Outcome::Accepted { .. })));
        } else {
            assert!(matches!(result, Err(Error::Transport)));
        }
    }
    let f = Fixture::new();
    let mut root = f.root();
    let server = Server::fixed(302, "Location: file:///not-read\r\n", b"");
    assert!(matches!(
        fetch(&mut root, &server, None),
        Err(Error::Transport)
    ));
}
#[test]
fn publication_faults_preserve_complete_inbox_after_rename() {
    for point in [
        Point::BodySynced,
        Point::ReceiptSynced,
        Point::DirectorySynced,
        Point::Renamed,
        Point::ParentsSynced,
    ] {
        let f = Fixture::new();
        let root = f.root();
        let server = Server::fixed(200, "", b"body");
        let result = Fetcher::new().fetch_inner(
            &root,
            feed(),
            &server.url,
            Prior::matched(None),
            || Ok(200),
            |p| {
                if p == point {
                    Err(io::Error::other("injected failure"))
                } else {
                    Ok(())
                }
            },
        );
        assert!(result.is_err());
        let inbox = f.0.join("spool/inbox/test_feed");
        if matches!(point, Point::Renamed | Point::ParentsSynced) {
            assert!(matches!(result, Err(Error::PublicationUncertain(_))));
            assert_eq!(fs::read(inbox.join("body")).unwrap(), b"body");
            let _: Receipt =
                serde_json::from_reader(File::open(inbox.join("receipt.json")).unwrap()).unwrap();
        } else {
            assert!(!inbox.exists());
        }
        assert!(!f.0.join("spool/fetch/test_feed").exists());
    }
}
#[test]
fn root_lock_and_stale_staging_are_preserved() {
    let f = Fixture::new();
    let mut root = f.root();
    assert!(Root::open(&f.0).is_err());
    let staging = f.0.join("spool/fetch/test_feed");
    fs::create_dir(&staging).unwrap();
    fs::write(staging.join("body"), b"keep").unwrap();
    let server = Server::fixed(200, "", b"new");
    assert!(matches!(
        fetch(&mut root, &server, None),
        Err(Error::StaleStaging)
    ));
    assert_eq!(fs::read(staging.join("body")).unwrap(), b"keep");
    drop(root);
    assert!(Root::open(&f.0).is_ok());
}
#[test]
fn timeout_does_not_accept_body() {
    let f = Fixture::new();
    let root = f.root();
    let server = Server::new(|_| {
        thread::park_timeout(Duration::from_millis(100));
        b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\nx".to_vec()
    });
    let result = Fetcher::with_limits(8, Duration::from_millis(10)).fetch_inner(
        &root,
        feed(),
        &server.url,
        Prior::matched(None),
        || Ok(200),
        |_| Ok(()),
    );
    assert!(matches!(
        result,
        Err(Error::Transport) | Err(Error::Timeout)
    ));
    assert!(!f.0.join("spool/inbox/test_feed").exists());
}

#[test]
fn decoded_gzip_body_is_subject_to_size_limit() {
    let f = Fixture::new();
    let root = f.root();
    let compressed = [
        31, 139, 8, 0, 0, 0, 0, 0, 2, 3, 51, 52, 50, 54, 49, 53, 51, 183, 176, 4, 0, 38, 57, 244,
        203, 9, 0, 0, 0,
    ];
    let server = Server::fixed(200, "Content-Encoding: gzip\r\n", &compressed);
    let result = Fetcher::with_limits(8, TIMEOUT).fetch_inner(
        &root,
        feed(),
        &server.url,
        Prior::matched(None),
        || Ok(200),
        |_| Ok(()),
    );
    assert!(matches!(result, Err(Error::TooLarge)));
    assert!(!f.0.join("spool/inbox/test_feed").exists());
}
#[test]
fn invalid_persisted_validator_is_an_error_not_a_panic() {
    let f = Fixture::new();
    let root = f.root();
    let prev = Receipt {
        last_modified: Some(u64::MAX),
        ..previous()
    };
    let result = Fetcher::new().fetch_inner(
        &root,
        feed(),
        "http://127.0.0.1:1",
        Prior::matched(Some(&prev)),
        || Ok(200),
        |_| Ok(()),
    );
    assert!(matches!(result, Err(Error::InvalidClock)));
}

#[test]
fn configured_request_options_preserve_reference_precedence() {
    let fixture = Fixture::new();
    let root = fixture.root();
    let server = Server::fixed(200, "", b"1.2.3.4\n");
    let source=crate::catalog::Source {
        attributes:std::collections::BTreeMap::from([
            ("downloader".into(),"curl".into()),
            ("downloader_options".into(),"--data a=1 -X patch --user user:pass -H 'Authorization: ignored' -H 'User-Agent: fixture'".into()),
            ("no_if_modified_since".into(),"false".into()),
        ]),..Default::default()
    };
    let fetcher = Fetcher::for_source(&source).unwrap();
    assert!(matches!(
        fetcher
            .fetch_inner(
                &root,
                feed(),
                &server.url,
                Prior::matched(Some(&previous())),
                || Ok(200),
                |_| Ok(())
            )
            .unwrap(),
        Outcome::Accepted { .. }
    ));
    let requests = server.requests.lock().unwrap();
    let request = requests[0].to_ascii_lowercase();
    assert!(request.starts_with("patch / http/1.1\r\n"));
    assert!(request.contains("authorization: basic dxnlcjpwyxnz\r\n"));
    assert!(request.contains("user-agent: fixture\r\n"));
    assert!(!request.contains("if-modified-since:"));
    assert!(request.contains("content-type: application/x-www-form-urlencoded\r\n"));
}
#[test]
fn static_sources_use_the_same_durable_acceptance_path() {
    let source = crate::catalog::Source {
        static_entries: vec!["1.2.3.4".into(), "2.3.4.5/24".into()],
        ..Default::default()
    };
    let fixture = Fixture::new();
    let mut root = fixture.root();
    let outcome = crate::acquire::fetch(&mut root, feed(), &source, None).unwrap();
    let Outcome::Accepted { inbox, mut receipt } = outcome else {
        panic!("expected accepted static source")
    };
    assert_eq!(
        fs::read(inbox.join("body")).unwrap(),
        b"1.2.3.4\n2.3.4.5/24\n"
    );
    let other = Fixture::new();
    let mut root = other.root();
    receipt.stamp = 100;
    let digest = Fetcher::for_source(&source).unwrap().request_digest("");
    Prior::load(&root, feed(), None, digest)
        .unwrap()
        .stage(&receipt)
        .unwrap();
    assert_eq!(
        crate::acquire::fetch(&mut root, feed(), &source, Some(&receipt)).unwrap(),
        Outcome::Unchanged
    );
    let mut fetcher = Fetcher::new();
    fetcher.max_bytes = 3;
    assert!(matches!(
        fetcher.accept(&mut root, feed(), b"four".as_slice(), None),
        Err(Error::TooLarge)
    ));
    assert!(!root
        .path()
        .join("spool/inbox")
        .join(feed().as_str())
        .exists());
}

#[test]
fn local_reader_errors_remain_storage_failures() {
    struct Broken;
    impl Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("injected local read failure"))
        }
    }
    let fixture = Fixture::new();
    let mut root = fixture.root();
    let fetcher = Fetcher::for_source(&crate::catalog::Source::default()).unwrap();
    let error = fetcher
        .accept(&mut root, FeedName::new("broken").unwrap(), Broken, None)
        .unwrap_err();
    assert!(matches!(error, Error::Io(_)));
    assert!(error.requires_recovery());
}

#[test]
fn unchanged_body_refreshes_or_clears_validator_across_restarts() {
    let fixture = Fixture::new();
    let calls = AtomicU64::new(0);
    let server = Server::new(move |_| {
        let header = match calls.fetch_add(1, Ordering::Relaxed) {
            0 => "Last-Modified: Thu, 01 Jan 1970 00:01:00 GMT\r\n",
            1 => "Last-Modified: Thu, 01 Jan 1970 00:02:00 GMT\r\n",
            2 | 4 => return b"HTTP/1.1 304 Test\r\nConnection: close\r\n\r\n".to_vec(),
            _ => "",
        };
        format!("HTTP/1.1 200 Test\r\n{header}Content-Length: 4\r\nConnection: close\r\n\r\nsame")
            .into_bytes()
    });
    let source = crate::catalog::Source {
        url: Some(format!("{}/private-path", server.url)),
        ..Default::default()
    };
    let Outcome::Accepted { inbox, receipt } =
        crate::acquire::fetch(&mut fixture.root(), feed(), &source, None).unwrap()
    else {
        panic!("expected new body")
    };
    fs::rename(inbox, fixture.0.join("applied")).unwrap();
    assert_eq!(receipt.last_modified, Some(60));
    for _ in 0..3 {
        assert_eq!(
            crate::acquire::fetch(&mut fixture.root(), feed(), &source, Some(&receipt)).unwrap(),
            Outcome::Unchanged
        );
    }
    assert!(matches!(
        crate::acquire::fetch(&mut fixture.root(), feed(), &source, Some(&receipt)),
        Err(crate::acquire::Error::Fetch(Error::UnexpectedNotModified))
    ));
    let requests = server.requests.lock().unwrap();
    for (request, expected) in requests.iter().zip([
        None,
        Some("00:01:00"),
        Some("00:02:00"),
        Some("00:02:00"),
        None,
    ]) {
        let request = request.to_ascii_lowercase();
        assert_eq!(request.contains("if-modified-since:"), expected.is_some());
        if let Some(time) = expected {
            assert!(request.contains(time));
        }
    }
    let metadata = fs::read_to_string(fixture.0.join("spool/validators/test_feed.json")).unwrap();
    assert!(!metadata.contains("private-path"));
    assert!(!metadata.contains(&server.url));
}

#[test]
fn changed_identity_requires_reinterpretation_without_resetting_stamp() {
    let fixture = Fixture::new();
    let root = fixture.root();
    let server = Server::fixed(
        200,
        "Last-Modified: Thu, 01 Jan 1970 00:01:00 GMT\r\n",
        b"same",
    );
    let mut source = crate::catalog::Source {
        url: Some(server.url.clone()),
        ..Default::default()
    };
    let mut previous = None;
    for i in 0..4 {
        match i {
            1 => source.url = Some(format!("{}/other", server.url)),
            2 => source.processor.push(crate::catalog::ProcessorStep {
                name: "remove_comments".into(),
                args: Default::default(),
            }),
            3 => source.history.push(1440),
            _ => {}
        }
        let Outcome::Accepted { inbox, receipt } =
            crate::acquire::fetch_scheduled(&root, feed(), &source, previous.as_ref()).unwrap()
        else {
            panic!("unchanged shortcut on configuration change")
        };
        fs::rename(inbox, fixture.0.join(format!("applied-{i}"))).unwrap();
        assert_eq!(receipt.stamp, 60 + i);
        previous = Some(receipt);
    }
    for request in server.requests.lock().unwrap().iter() {
        assert!(!request.to_ascii_lowercase().contains("if-modified-since:"));
    }
}

#[test]
fn validator_requires_matching_applied_receipt_even_after_rejection() {
    let fixture = Fixture::new();
    let root = fixture.root();
    let applied = previous();
    let candidate = Receipt {
        stamp: 101,
        last_modified: Some(90),
        ..previous()
    };
    let lookup = |p| Prior::load(&root, feed(), p, "digest".into()).unwrap();
    lookup(None).stage(&applied).unwrap();
    lookup(Some(&applied)).stage(&candidate).unwrap();
    assert_eq!(lookup(Some(&applied)).last_modified, Some(60));
    assert_eq!(lookup(Some(&candidate)).last_modified, Some(90));
    let unrelated = Receipt {
        hash: "other".into(),
        ..previous()
    };
    let prior = lookup(Some(&unrelated));
    assert_eq!(prior.last_modified, None);
    assert!(!prior.unchanged(&unrelated.hash));
}

#[test]
fn disabled_or_manual_conditionals_cannot_authorize_304() {
    let fixture = Fixture::new();
    let root = fixture.root();
    let server = Server::fixed(304, "", b"");
    let source = crate::catalog::Source {
        attributes: std::collections::BTreeMap::from([
            ("no_if_modified_since".into(), "true".into()),
            (
                "downloader_options".into(),
                "-H 'If-Modified-Since: custom' -H 'If-None-Match: *'".into(),
            ),
        ]),
        ..Default::default()
    };
    let fetcher = Fetcher::for_source(&source).unwrap();
    assert!(matches!(
        fetcher.fetch_component(&root, feed(), &server.url, Some(60)),
        Err(Error::UnexpectedNotModified)
    ));
    let request = server.requests.lock().unwrap()[0].to_ascii_lowercase();
    assert!(!request.contains("if-modified-since:"));
    assert!(!request.contains("if-none-match:"));
}

#[test]
fn redirected_target_never_inherits_a_validator() {
    let f = Fixture::new();
    let mut root = f.root();
    let target = Server::fixed(
        200,
        "Last-Modified: Thu, 01 Jan 1970 00:00:50 GMT\r\n",
        b"new",
    );
    let server = Server::fixed(302, &format!("Location: {}/v2\r\n", target.url), b"");
    let Outcome::Accepted { receipt, .. } = fetch(&mut root, &server, Some(&previous())).unwrap()
    else {
        panic!()
    };
    assert_eq!(receipt.last_modified, None);
    assert!(!target.requests.lock().unwrap()[0]
        .to_lowercase()
        .contains("if-modified-since"));
}

#[test]
#[ignore = "requires a disposable imported clone and a refreshed private Go snapshot"]
fn replay_changed_downloads() {
    replay::run().unwrap();
}

#[path = "replay.rs"]
mod replay;
