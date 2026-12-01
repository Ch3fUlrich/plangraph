use super::sweep::sweep;
use super::sweep_tests::{live, tasks, World};
use super::{cancel_item, scan};
use std::collections::BTreeMap;

#[test]
fn keeper_conflict_is_quarantined_and_missing_successor_counts_as_closed() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    let temp = tempfile::tempdir().unwrap();
    scan(
        &mut World {
            prs: vec![live(5, "s5")],
        },
        "o/r",
        temp.path(),
        &BTreeMap::new(),
        false,
        |_| Ok(false),
    )
    .unwrap();
    let task = tasks(temp.path()).pop().unwrap();
    let token = temp.path().join("token");
    std::fs::write(&token, "fixture-token").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let env = BTreeMap::from([
        (
            "PG_URL".into(),
            format!("http://{}", listener.local_addr().unwrap()),
        ),
        ("PG_TOKEN_FILE".into(), token.display().to_string()),
    ]);
    let posts = Arc::new(AtomicUsize::new(0));
    let closed = Arc::new(AtomicBool::new(false));
    let stop = Arc::new(AtomicBool::new(false));
    let (observed, human_closed, shutdown) = (posts.clone(), closed.clone(), stop.clone());
    let suffix = format!("-R{}", task.run_id);
    let refusal = format!(
        r#"{{"error":"conflict","msg":"{} has active dependents"}}"#,
        task.key
    );
    let server = std::thread::spawn(move || {
        let mut successor_missing = false;
        while !shutdown.load(Ordering::SeqCst) {
            let (mut stream, _) = match listener.accept() {
                Ok(socket) => socket,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(1));
                    continue;
                }
                Err(error) => panic!("{error}"),
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut reader = BufReader::new(&stream);
            let mut request = String::new();
            reader.read_line(&mut request).unwrap();
            let mut length = 0;
            loop {
                let mut header = String::new();
                if reader.read_line(&mut header).unwrap() == 0 || header == "\r\n" {
                    break;
                }
                if let Some(value) = header.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
            }
            let missing = (
                "404 Not Found",
                r#"{"error":"not_found","msg":"private body"}"#,
            );
            let (code, body) = if request.starts_with("POST ") {
                let mut payload = vec![0; length];
                reader.read_exact(&mut payload).unwrap();
                let request: serde_json::Value = serde_json::from_slice(&payload).unwrap();
                observed.fetch_add(1, Ordering::SeqCst);
                if request["key"].as_str().unwrap().ends_with(&suffix) {
                    successor_missing = true;
                    missing
                } else {
                    ("409 Conflict", refusal.as_str())
                }
            } else if request.contains(&suffix) && successor_missing {
                missing
            } else if human_closed.load(Ordering::SeqCst) {
                ("200 OK", r#"{"state":"done"}"#)
            } else {
                ("200 OK", r#"{"state":"open"}"#)
            };
            write!(stream, "HTTP/1.1 {code}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
    });
    let run = || {
        sweep(
            &mut World { prs: vec![] },
            temp.path(),
            false,
            |key, reason| cancel_item(true, &env, key, reason),
        )
        .unwrap()
    };
    let first = run();
    let refusal_path = temp.path().join("cancel-active-dependents.json");
    let recorded = std::fs::read_to_string(&refusal_path);
    let second = run();
    closed.store(true, Ordering::SeqCst);
    let third = run();
    stop.store(true, Ordering::SeqCst);
    server.join().unwrap();
    assert_eq!(posts.load(Ordering::SeqCst), 2);
    let recorded: BTreeMap<String, i64> = serde_json::from_str(&recorded.unwrap()).unwrap();
    assert_eq!(recorded.keys().collect::<Vec<_>>(), [&task.key]);
    assert_eq!(std::fs::read_to_string(refusal_path).unwrap(), "{}");
    assert!(
        first.iter().any(|row| row.contains("active dependents")),
        "{first:?}"
    );
    assert!(second.is_empty(), "{second:?}");
    assert!(
        !first
            .iter()
            .any(|row| row.contains("pending") || row.contains("private body")),
        "{first:?}"
    );
    assert!(third.is_empty(), "{third:?}");
    assert!(tasks(temp.path()).is_empty());
}
