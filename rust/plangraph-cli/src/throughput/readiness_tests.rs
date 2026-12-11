use super::*;
use serde_json::json;

const REPO: &str = "example/repo";
const PROJECT: &str = "demo";
const ITEM: &str = "demo:CHILD";

fn ready_item() -> Value {
    json!({"key": ITEM, "project": PROJECT, "ready_status":"ready", "base_sha":"accepted-parent"})
}

fn census(items: Vec<Value>, unknown: Vec<Value>, warnings: Vec<Value>) -> Value {
    json!({"items":items,"in_progress":[],"needs_reconcile":[],"unknown":unknown,"warnings":warnings})
}

fn observation(at: i64, seq: u64, ready: Value) -> Observation {
    Observation {
        started: at,
        observed: at,
        cursor: seq,
        census: Decisions::parse(PROJECT, &ready).ok(),
    }
}

#[test]
fn keeper_ready_through_an_accepted_train_parent_is_retained() {
    let result = Decisions::parse(PROJECT, &census(vec![ready_item()], vec![], vec![])).unwrap();
    assert_eq!(result.state(ITEM), Status::Ready);
}

#[test]
fn sample_reads_keeper_ready_and_persists_its_committed_cursor() {
    use std::{
        fs,
        io::{BufRead, BufReader, Write},
        net::TcpListener,
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let event_page = json!({"rows":[],"next_cursor":3,"more":false});
        for (query, body) in [
            ("/v1/events?since=2&limit=500", event_page.clone()),
            (
                "/v1/ready?fmt=json&all=1&agent=1&include_merged=1&project=demo",
                census(vec![ready_item()], vec![], vec![]),
            ),
            ("/v1/events?since=3&limit=1", event_page),
        ] {
            let (mut socket, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&socket);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line.trim_end(), format!("GET {query} HTTP/1.1"));
            while !line.trim().is_empty() {
                line.clear();
                reader.read_line(&mut line).unwrap();
            }
            let body = body.to_string();
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
    });
    let temp = tempfile::tempdir().unwrap();
    let db = Db(temp.path().join("landing.sqlite"));
    Connection::open(&db.0).unwrap();
    let token = temp.path().join("token");
    let snapshot = temp.path().join("snapshot");
    fs::write(&token, "fixture").unwrap();
    fs::write(&snapshot, r#"{"head_seq":2}"#).unwrap();
    let env = Env::from([
        ("PG_URL".into(), format!("http://{address}")),
        ("PG_TOKEN_FILE".into(), token.to_string_lossy().into_owned()),
    ]);
    let outcome = observe(&db, &env, REPO, PROJECT, &snapshot).unwrap();
    assert_eq!(outcome["written"], true);
    assert_eq!(outcome["event_cursor"], 3);
    assert!(outcome["gap"].is_null());
    assert_eq!(
        report(&Connection::open(&db.0).unwrap(), REPO).unwrap()["observations"],
        1
    );
    server.join().unwrap();
}

#[test]
fn done_dependencies_with_stale_inventory_are_unknown() {
    let result = Decisions::parse(
        PROJECT,
        &census(
            vec![],
            vec![json!({"key":ITEM,"ready_status":"unknown","depends_on":["demo:DONE"]})],
            vec![json!({"project":PROJECT,"status":"stale"})],
        ),
    )
    .unwrap();
    assert_eq!(result.state(ITEM), Status::Unknown);
}

#[test]
fn inventory_refresh_can_change_preclaim_readiness_without_a_keeper_event() {
    let mut db = Connection::open_in_memory().unwrap();
    let ready = || census(vec![ready_item()], vec![], vec![]);
    let blocked = || census(vec![], vec![], vec![]);
    save(&mut db, REPO, PROJECT, &observation(10, 2, blocked())).unwrap();
    save(&mut db, REPO, PROJECT, &observation(30, 2, ready())).unwrap();
    save(&mut db, REPO, PROJECT, &observation(50, 2, blocked())).unwrap();
    let report = report(&db, REPO).unwrap();
    assert_eq!(report["blocked_to_ready"], 1);
    assert_eq!(report["ready_to_blocked"], 1);
    let previous: i64 = db
        .query_row(
            "SELECT previous_at FROM throughput_readiness WHERE observed_at=30",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(previous, 10);
}

#[test]
fn wide_wait_interval_reports_two_medians_and_covered_landings() {
    let mut db = Connection::open_in_memory().unwrap();
    db.execute_batch("CREATE TABLE throughput_item_landing(repo,item,landed);
        INSERT INTO throughput_item_landing VALUES('example/repo','demo:CHILD',100),('example/repo','demo:UNKNOWN',100);").unwrap();
    save(
        &mut db,
        REPO,
        PROJECT,
        &observation(10, 2, census(vec![], vec![], vec![])),
    )
    .unwrap();
    save(
        &mut db,
        REPO,
        PROJECT,
        &observation(40, 3, census(vec![ready_item()], vec![], vec![])),
    )
    .unwrap();
    let report = report(&db, REPO).unwrap();
    assert_eq!(report["wait"]["eligible"], 2);
    assert_eq!(report["wait"]["covered"], 1);
    assert_eq!(report["wait"]["median_lower_seconds"], 60.0);
    assert_eq!(report["wait"]["median_upper_seconds"], 90.0);
}

#[test]
fn collapsed_events_do_not_produce_wait_bounds() {
    let mut db = Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE TABLE throughput_item_landing(repo,item,landed);
        INSERT INTO throughput_item_landing VALUES('example/repo','demo:CHILD',100);",
    )
    .unwrap();
    save(
        &mut db,
        REPO,
        PROJECT,
        &observation(10, 2, census(vec![], vec![], vec![])),
    )
    .unwrap();
    save(
        &mut db,
        REPO,
        PROJECT,
        &observation(40, 4, census(vec![ready_item()], vec![], vec![])),
    )
    .unwrap();
    let report = report(&db, REPO).unwrap();
    assert_eq!(report["observation_gaps"], 1);
    assert_eq!(report["wait"]["covered"], 0);
    assert!(report["wait"]["median_lower_seconds"].is_null());
}
