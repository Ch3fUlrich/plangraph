use super::*;
use serde_json::json;

#[test]
fn keeper_cancel_classifies_only_known_status_and_error_pairs() {
    let key = "plangraph:CI-FIX-example";
    let conflict = json!({"error":"conflict","msg":format!("{key} has active dependents")});
    assert_eq!(
        cancel_refusal(409, key, &conflict),
        Some(Cancellation::Refused(format!(
            "HTTP 409 conflict {key} has active dependents"
        )))
    );
    assert_eq!(cancel_refusal(503, key, &conflict), None);
    assert_eq!(
        cancel_refusal(409, key, &json!({"error":"conflict","msg":"state changed"})),
        None
    );
    assert_eq!(
        cancel_refusal(404, key, &json!({"error":"not_found"})),
        Some(Cancellation::Closed)
    );
    assert_eq!(
        cancel_refusal(404, key, &json!({"error":"forbidden"})),
        None
    );
}
#[derive(Default)]
struct Recorded {
    items: BTreeMap<String, Value>,
    creates: Vec<Value>,
    lose_reply: bool,
}
impl Keeper for Recorded {
    fn show(&mut self, key: &str) -> Result<Option<Value>> {
        Ok(self.items.get(key).cloned())
    }
    fn create(&mut self, item: Value) -> CreateResult<()> {
        self.creates.push(item.clone());
        self.items.insert(
            format!("plangraph:{}", item["id"].as_str().unwrap()),
            json!({"state":"open","description":item["description"]}),
        );
        if self.lose_reply {
            Err("lost reply".into())
        } else {
            Ok(())
        }
    }
}
fn task() -> Task {
    Task {
        key: "plangraph:CI-FIX-example".into(),
        head: "main".into(),
        pr: None,
        run_id: 900,
        job: "pytest".into(),
        test: ["tests", "test_credential_guard.py::test_x"].join("/"),
        excerpt: "timestamp context\n".repeat(40),
        priority: 10,
        keeper_defined: false,
        keeper_key: None,
        sha: None,
        sightings: vec![],
    }
}
#[test]
fn keeper_definition_obeys_caps_guard_and_default_tier() {
    let mut task = task();
    task.test.push_str(&"long界".repeat(100));
    task.excerpt = "timestamp 界 context\n".repeat(400);
    let item = definition(&task, &task.key);
    assert!(item["title"].as_str().unwrap().chars().count() <= 200);
    let desc = item["description"].as_str().unwrap();
    assert!(desc.chars().count() <= 2000);
    assert!(desc.contains("Why:"));
    assert!(desc.contains("How:"));
    assert!(!item["title"]
        .as_str()
        .unwrap()
        .contains(&["tests", "test_credential_guard"].join("/")));
    assert_eq!(contract_text(desc, 2000), desc);
    assert!(item.get("review_tier").is_none());
    assert_eq!(item["priority"], 10);
    assert_eq!(item["under"], PARENT);
}
#[test]
fn closed_card_gets_one_successor_and_lost_reply_is_idempotent() {
    let mut task = task();
    let mut keeper = Recorded::default();
    keeper.items.insert(PARENT.into(), json!({"state":"open"}));
    keeper.items.insert(
        task.key.clone(),
        json!({"state":"done","description":"[ci-watch-run:899]"}),
    );
    keeper.lose_reply = true;
    assert!(deliver(&mut keeper, &mut task).is_err());
    keeper.lose_reply = false;
    assert!(deliver(&mut keeper, &mut task).unwrap());
    assert_eq!(keeper.creates.len(), 1);
    assert_eq!(
        task.keeper_key.as_deref(),
        Some("plangraph:CI-FIX-example-R900")
    );
    assert!(deliver(&mut keeper, &mut task).unwrap());
    assert_eq!(keeper.creates.len(), 1);
    keeper.items.insert(
        task.keeper_key.clone().unwrap(),
        json!({"state":"done","description":"[ci-watch-run:900]"}),
    );
    assert!(deliver(&mut keeper, &mut task).unwrap());
    assert_eq!(keeper.creates.len(), 1);
    task.run_id = 901;
    assert!(deliver(&mut keeper, &mut task).unwrap());
    assert_eq!(keeper.creates.len(), 2);
}
#[test]
fn active_card_is_reused_and_closed_parent_is_reported() {
    let mut task = task();
    let mut keeper = Recorded::default();
    keeper
        .items
        .insert(task.key.clone(), json!({"state":"claimed"}));
    assert!(deliver(&mut keeper, &mut task).unwrap());
    assert!(keeper.creates.is_empty());
    keeper.items.clear();
    keeper.items.insert(PARENT.into(), json!({"state":"done"}));
    assert!(deliver(&mut keeper, &mut task)
        .unwrap_err()
        .contains("must be active"));
    assert!(keeper.creates.is_empty());
}
#[test]
fn a_create_whose_reply_is_lost_leaves_the_attempted_key_on_the_row() {
    let mut task = task();
    let mut keeper = Recorded::default();
    keeper.items.insert(PARENT.into(), json!({"state":"open"}));
    keeper.items.insert(
        task.key.clone(),
        json!({"state":"done","description":"[ci-watch-run:899]"}),
    );
    keeper.lose_reply = true;
    assert!(deliver(&mut keeper, &mut task).is_err());
    // The item exists under the successor key and the row still names it.
    assert!(keeper.items.contains_key("plangraph:CI-FIX-example-R900"));
    assert_eq!(
        task.keeper_key.as_deref(),
        Some("plangraph:CI-FIX-example-R900")
    );
}

#[test]
fn the_selected_key_is_on_disk_when_the_create_is_issued() {
    /// Reads the row file at the moment of the create.
    struct Watching {
        inner: Recorded,
        path: std::path::PathBuf,
        on_disk_at_create: Option<Option<String>>,
    }
    impl Keeper for Watching {
        fn show(&mut self, key: &str) -> Result<Option<Value>> {
            self.inner.show(key)
        }
        fn create(&mut self, item: Value) -> CreateResult<()> {
            self.on_disk_at_create = Some(
                super::super::load_tasks(&self.path)
                    .unwrap()
                    .values()
                    .next()
                    .and_then(|row| row.keeper_key.clone()),
            );
            self.inner.create(item)
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tasks.jsonl");
    let mut task = task();
    // The row exists without a key, as the scan saves it before it defines.
    let mut rows = BTreeMap::new();
    rows.insert(task.key.clone(), task.clone());
    super::super::save_tasks(&path, &rows).unwrap();
    let mut keeper = Watching {
        inner: Recorded::default(),
        path: path.clone(),
        on_disk_at_create: None,
    };
    keeper
        .inner
        .items
        .insert(PARENT.into(), json!({"state":"open"}));
    keeper.inner.items.insert(
        task.key.clone(),
        json!({"state":"done","description":"[ci-watch-run:899]"}),
    );
    assert!(deliver_with(&mut keeper, &mut task, &mut |t| persist_row(&path, t)).unwrap());
    assert_eq!(
        keeper.on_disk_at_create,
        Some(Some("plangraph:CI-FIX-example-R900".to_owned())),
        "the key was only in memory when the create went out"
    );
}

#[test]
fn forbidden_create_keeps_its_reason_and_is_attempted_once() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;
    let dir = tempfile::tempdir().unwrap();
    let token = dir.path().join("fixture-token");
    std::fs::write(&token, "test-token").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let env = BTreeMap::from([
        (
            "PG_URL".into(),
            format!("http://{}", listener.local_addr().unwrap()),
        ),
        ("PG_TOKEN_FILE".into(), token.display().to_string()),
    ]);
    let stop = AtomicBool::new(false);
    let creates = AtomicUsize::new(0);
    let path = dir.path().join("tasks.jsonl");
    let mut task = task();
    let (first, second) = std::thread::scope(|scope| {
        scope.spawn(|| {
            while !stop.load(Ordering::Relaxed) {
                let (mut stream, _) = match listener.accept() {
                    Ok(connection) => connection,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(1));
                        continue;
                    }
                    Err(error) => panic!("{error}"),
                };
                stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let request = line.clone();
                let mut length = 0;
                loop {
                    line.clear();
                    if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                }
                reader.read_exact(&mut vec![0; length]).unwrap();
                let (status, body) = if request.starts_with("POST ") {
                    creates.fetch_add(1, Ordering::Relaxed);
                    ("403 Forbidden", r#"{"error":"forbidden","msg":"only the project owner may create lanes"}"#)
                } else if request.contains(PARENT) {
                    ("200 OK", r#"{"state":"open"}"#)
                } else {
                    ("404 Not Found", r#"{"error":"not_found"}"#)
                };
                write!(stream, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        let first = define(&env, &mut task, &path);
        let second = define(&env, &mut task, &path);
        stop.store(true, Ordering::Relaxed);
        (first, second)
    });
    assert_eq!(first, Ok(false));
    assert_eq!(second, Ok(false));
    assert_eq!(creates.load(Ordering::Relaxed), 1);
    let ledger = std::fs::read_to_string(dir.path().join("create-refusals.json")).unwrap();
    assert!(
        ledger.contains("only the project owner may create lanes"),
        "{ledger}"
    );
}

/// Repeated observations of the same main failure create a single fix on the CI health goal.
#[test]
fn main_failure_uses_a_dedicated_goal_and_reuses_the_open_fix() {
    let mut task = task();
    let mut keeper = Recorded::default();
    assert!(deliver(&mut keeper, &mut task).unwrap());
    task.run_id += 1;
    assert!(deliver(&mut keeper, &mut task).unwrap());
    assert_eq!(keeper.creates.len(), 2);
    assert_eq!(keeper.creates[0]["id"], "MAIN-CI-HEALTH");
    assert_eq!(keeper.creates[1]["under"], "plangraph:MAIN-CI-HEALTH");
    assert!(!keeper.items.contains_key("plangraph:PH-ORCH-SETUP"));
}
