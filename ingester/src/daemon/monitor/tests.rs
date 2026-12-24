use super::*;
use std::sync::mpsc::{channel, Receiver, Sender};

#[test]
fn loopback_only_latest_snapshot_and_bounded_shutdown() {
    let path = std::env::temp_dir().join(format!("ingester-monitor-{}", std::process::id()));
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&path).unwrap();
    let root = Root::open(&path).unwrap();
    assert!(
        matches!(StatusServer::start(root.path(),"0.0.0.0:0".parse().unwrap()),Err(e) if e.kind()==io::ErrorKind::InvalidInput)
    );
    let monitor = StatusServer::start(root.path(), "127.0.0.1:0".parse().unwrap()).unwrap();
    let addr = monitor.address();
    let request = |line: &str| {
        let mut client = TcpStream::connect(addr).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        write!(client, "{line} HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).unwrap();
        response
    };
    assert!(request("GET /status").starts_with("HTTP/1.1 503"));
    let file = path.join("run/status.json");
    for snapshot in [r#"{"time":1}"#, r#"{"time":222}"#] {
        let tmp = path.join("run/next");
        fs::write(&tmp, snapshot).unwrap();
        fs::rename(tmp, &file).unwrap();
        let response = request("GET /status");
        assert!(response.starts_with("HTTP/1.1 200"));
        assert_eq!(response.split_once("\r\n\r\n").unwrap().1, snapshot);
        assert!(response.contains(&format!("Content-Length: {}\r\n", snapshot.len())));
    }
    fs::write(&file, br#"{"phase":"failed","last_known_at":17,"feeds":{"sample":{"status":"applied"},"other":{}},"merges":{}}"#).unwrap();
    let get = |line: &str| {
        let response = request(line);
        assert!(response.starts_with("HTTP/1.1 200"));
        let (headers, body) = response.split_once("\r\n\r\n").unwrap();
        assert!(headers.contains(&format!("Content-Length: {}\r\n", body.len())));
        serde_json::from_str::<serde_json::Value>(body).unwrap()
    };
    assert_eq!(get("GET /status"), get("GET /api/v1/status"));
    let all = get("GET /api/v1/feeds");
    assert_eq!(all["feeds"].as_object().unwrap().len(), 2);
    assert!(all.get("merges").is_none());
    let one = get("GET /api/v1/feeds/sample");
    assert_eq!(one["name"], "sample");
    assert_eq!(one["feed"], all["feeds"]["sample"]);
    assert_eq!(one["last_known_at"], 17);
    assert!(one.get("feeds").is_none());
    for line in [
        "GET /api/v1/feeds/missing",
        "GET /api/v1/feeds/../sample",
        "GET /api/v1/feeds/%2f",
    ] {
        assert!(request(line).starts_with("HTTP/1.1 404"));
    }
    assert!(request("POST /status").starts_with("HTTP/1.1 405"));
    assert!(request("GET /status/../other").starts_with("HTTP/1.1 404"));
    let mut large = TcpStream::connect(addr).unwrap();
    large
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    large.write_all(&[b'a'; 8192]).unwrap();
    let mut response = String::new();
    large.read_to_string(&mut response).unwrap();
    assert!(response.starts_with("HTTP/1.1 431"));

    let mut slow = TcpStream::connect(addr).unwrap();
    slow.write_all(b"GET /status").unwrap();
    assert!(request("GET /status").starts_with("HTTP/1.1 200"));
    let start = Instant::now();
    drop(monitor);
    assert!(start.elapsed() < DEADLINE);
    assert!(TcpStream::connect(addr).is_err());
    drop(root);
    fs::remove_dir_all(path).unwrap();
}

struct Stalled {
    line: Sender<Vec<u8>>,
    release: Receiver<()>,
}
impl Write for Stalled {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.line.send(data.to_vec()).unwrap();
        self.release.recv_timeout(Duration::from_secs(3)).unwrap();
        Err(io::ErrorKind::BrokenPipe.into())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn stalled_logger_counts_losses_and_cannot_hold_shutdown() {
    let (line, seen) = channel();
    let (release, gate) = channel();
    let logs = Logger::start(Some(Stalled {
        line,
        release: gate,
    }))
    .unwrap();
    logs.event("invalid name", None, 0);
    logs.event("accepted", Some("invalid/name"), 0);
    logs.event("accepted", Some("sample"), 123);
    let bytes = seen.recv_timeout(Duration::from_secs(3)).unwrap();
    assert_eq!(bytes.last(), Some(&b'\n'));
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
        serde_json::json!({"event":"accepted","feed":"sample","time":123})
    );
    for _ in 0..QUEUE + 4 {
        logs.event("idle", None, 124);
    }
    assert_eq!(logs.dropped.load(Relaxed), 6);
    let losses = logs.dropped.clone();
    let start = Instant::now();
    drop(logs);
    assert!(start.elapsed() < DEADLINE);
    for _ in 0..=QUEUE {
        release.send(()).unwrap();
    }
    assert_eq!(seen.into_iter().count(), QUEUE);
    assert_eq!(losses.load(Relaxed), 7 + QUEUE as u64);
}
