use super::github::Github;
use super::keeper::Cancellation;
use super::sweep::{close_main, sweep};
use super::sweep_tests::{live, tasks, World};
use super::{cancel_item, save_tasks, scan, Result};
use serde_json::{json, Value};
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
    let recorded: serde_json::Value = serde_json::from_str(&recorded.unwrap()).unwrap();
    assert_eq!(recorded.as_object().unwrap().len(), 1);
    let reason = recorded[&task.key]["reason"].as_str().unwrap();
    assert!(reason.contains(&format!("{} has active dependents", task.key)));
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

#[test]
fn merged_legacy_pr_head_closes_with_the_merge_go_decision() {
    const MERGE_SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    struct Merged;
    impl Github for Merged {
        fn pages(&mut self, _: &str, _: Option<&str>) -> Result<Vec<Value>> {
            Ok(vec![])
        }
        fn page(&mut self, _: &str, _: Option<&str>) -> Result<Vec<Value>> {
            unreachable!()
        }
        fn log(&mut self, _: u64) -> Result<String> {
            unreachable!()
        }
        fn rerun(&mut self, _: u64) -> Result<()> {
            unreachable!()
        }
        fn value(&mut self, endpoint: &str) -> Result<Value> {
            match endpoint {
                "pulls/5" => Ok(json!({
                    "state": "closed", "merged": true,
                    "merge_commit_sha": MERGE_SHA
                })),
                route if route.strip_prefix("commits/") == Some(MERGE_SHA) => {
                    Ok(json!({"commit": {"message": "Fix train (GO D-1234) (#5)\n\nD-9876"}}))
                }
                _ => panic!("{endpoint}"),
            }
        }
    }
    let dir = tempfile::tempdir().unwrap();
    scan(
        &mut World {
            prs: vec![live(5, "s5")],
        },
        "o/r",
        dir.path(),
        &BTreeMap::new(),
        false,
        |_| Ok(true),
    )
    .unwrap();
    let mut task = tasks(dir.path()).pop().unwrap();
    task.pr = None;
    save_tasks(
        &dir.path().join("tasks.jsonl"),
        &BTreeMap::from([(task.key.clone(), task)]),
    )
    .unwrap();
    let key = tasks(dir.path()).pop().unwrap().key;
    super::save(
        &dir.path().join("cancel-active-dependents.json"),
        &BTreeMap::from([(key, 123)]),
    )
    .unwrap();
    let mut requests = 0;
    sweep(&mut Merged, dir.path(), false, |_, reason| {
        assert_eq!(reason, Some("pull request #5 merged (GO D-1234)"));
        requests += 1;
        Ok(Cancellation::Closed)
    })
    .unwrap();
    assert_eq!(requests, 1);
    assert!(tasks(dir.path()).is_empty());
}

#[test]
fn main_close_checks_a_refused_key_without_repeating_the_cancel() {
    let dir = tempfile::tempdir().unwrap();
    let key = "plangraph:CI-FIX-example";
    let reason = format!("HTTP 409 conflict {key} has active dependents");
    let first = close_main(dir.path(), key, |_, cause| {
        assert_eq!(cause, Some("main is green again (D-7203)"));
        Ok(Cancellation::Refused(reason.clone()))
    })
    .unwrap();
    assert!(!first);
    let second = close_main(dir.path(), key, |_, cause| {
        assert_eq!(cause, None);
        Ok(Cancellation::Open)
    })
    .unwrap();
    assert!(!second);
    let closed = close_main(dir.path(), key, |_, cause| {
        assert_eq!(cause, None);
        Ok(Cancellation::Closed)
    })
    .unwrap();
    assert!(closed);
}
