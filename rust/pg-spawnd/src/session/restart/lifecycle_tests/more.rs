use super::*;
use crate::session::restart::retire::{retire_older, Retirement};

#[test]
fn a_refused_launch_names_the_launcher_stderr_and_the_retry_starts_from_the_handoff_alone() {
    let dir = tempfile::tempdir().unwrap();
    let marker = setup(dir.path());
    let host = Fake::new(
        vec![row(OLD, "routing-0001", Some("working"), 1)],
        vec![NEW1],
        vec![],
    );
    host.refusals.borrow_mut().push("PROMPT-STALE caps 1,2");
    let out = successor::run(&host, &ctx(dir.path()), &marker);
    assert_eq!(out, Outcome::Started(NEW1.to_owned()));
    assert_eq!(host.launches(), 2);
    let restart = fs::read_to_string(dir.path().join("state/launch/routing.restart.md")).unwrap();
    assert!(restart.starts_with("Restart from handoff "), "{restart}");
    assert!(!restart.contains("role prompt"), "{restart}");
    let calls = host.calls.borrow();
    assert!(calls[0].contains("--handoff ") && calls[0].contains("h.ready-snapshot.md"));

    let dir = tempfile::tempdir().unwrap();
    let marker = setup(dir.path());
    let host = Fake::new(
        vec![row(OLD, "routing-0001", Some("working"), 1)],
        vec![NEW1],
        vec![],
    );
    host.refusals
        .borrow_mut()
        .extend(["PROMPT-STALE one", "PROMPT-STALE two"]);
    let Outcome::Failed(why) = successor::run(&host, &ctx(dir.path()), &marker) else {
        panic!("launch must fail");
    };
    assert!(
        why.contains("launcher exit 2: noise | PROMPT-STALE two"),
        "{why}"
    );
    let (message, argv) = why
        .rsplit_once("; argv=")
        .expect("launcher argv in failure");
    assert!(message.contains("PROMPT-STALE two"));
    let argv: Vec<String> = serde_json::from_str(argv).unwrap();
    assert_eq!(&argv[..4], ["launcher", "session", "routing", "/work"]);
    assert!(argv
        .windows(2)
        .any(|pair| { pair[0] == "--handoff" && pair[1].ends_with("h.ready-snapshot.md") }));
    assert_eq!(host.alerts.borrow().len(), 1);
    assert!(host.alerts.borrow()[0].contains(&why));
}

#[test]
fn a_proven_start_promotes_the_pending_record_and_a_restart_reads_the_newer_of_the_two() {
    let dir = tempfile::tempdir().unwrap();
    let marker = setup(dir.path());
    let launch = dir.path().join("state/launch");
    let mut pending: Value =
        serde_json::from_str(&fs::read_to_string(launch.join("routing.json")).unwrap()).unwrap();
    pending["model"] = json!("newer-model");
    pending["session_id"] = json!(NEW1);
    fs::write(launch.join("routing.pending.json"), pending.to_string()).unwrap();
    let past = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
    fs::File::options()
        .write(true)
        .open(launch.join("routing.json"))
        .unwrap()
        .set_modified(past)
        .unwrap();
    assert_eq!(
        crate::session::restart::lifecycle::launch_spec(&dir.path().join("state"), "routing")
            .unwrap()["model"],
        "newer-model"
    );
    let host = Fake::new(
        vec![row(OLD, "routing-0001", Some("working"), 1)],
        vec![NEW1],
        vec![],
    );
    assert_eq!(
        successor::run(&host, &ctx(dir.path()), &marker),
        Outcome::Started(NEW1.to_owned())
    );
    assert!(!launch.join("routing.pending.json").exists());
    let record: Value =
        serde_json::from_str(&fs::read_to_string(launch.join("routing.json")).unwrap()).unwrap();
    assert_eq!(record["session_id"], NEW1);
    assert_eq!(record["model"], "newer-model");
}

#[test]
fn the_newest_live_session_retires_older_ones_except_attended_only_or_unlisted_roles() {
    let dir = tempfile::tempdir().unwrap();
    let roles = ["routing".to_owned()];
    let stops = |host: &Fake| -> Vec<String> {
        host.calls
            .borrow()
            .iter()
            .filter(|c| c.starts_with("claude stop"))
            .cloned()
            .collect()
    };
    let pair = || {
        vec![
            row(OLD, "routing-0001", Some("working"), 1),
            row(NEW1, "routing-0002", Some("working"), 2),
        ]
    };
    let host = Fake::new(pair(), vec![], vec![]);
    let out = retire_older(&host, &ctx(dir.path()), &roles);
    assert_eq!(
        out,
        vec![Retirement {
            role: "routing".to_owned(),
            retired: vec![OLD.to_owned()],
            failed: vec![]
        }]
    );
    assert_eq!(stops(&host), [format!("claude stop {}", &OLD[..8])]);
    let mut host = Fake::new(pair(), vec![], vec![]);
    host.attended = vec![OLD];
    assert!(retire_older(&host, &ctx(dir.path()), &roles).is_empty());
    assert!(stops(&host).is_empty());
    let host = Fake::new(pair(), vec![], vec![]);
    host.turns.borrow_mut().retain(|t| t != NEW1);
    assert!(retire_older(&host, &ctx(dir.path()), &roles).is_empty());
    let lone = Fake::new(
        vec![row(OLD, "routing-0001", Some("working"), 1)],
        vec![],
        vec![],
    );
    assert!(retire_older(&lone, &ctx(dir.path()), &roles).is_empty());
    let other = Fake::new(
        vec![
            row(OLD, "review-0001", Some("working"), 1),
            row(NEW1, "review-0002", Some("working"), 2),
        ],
        vec![],
        vec![],
    );
    assert!(retire_older(&other, &ctx(dir.path()), &roles).is_empty());
    assert!(stops(&other).is_empty());
}

#[test]
fn retirement_skips_a_role_whose_start_order_is_unknown_or_contradicts_the_counters() {
    let dir = tempfile::tempdir().unwrap();
    let roles = ["routing".to_owned()];
    // The newest has no startedAt: it would read as 0 and sort as the oldest.
    let mut fresh = row(NEW1, "routing-0002", Some("working"), 2);
    fresh.as_object_mut().unwrap().remove("startedAt");
    let host = Fake::new(
        vec![row(OLD, "routing-0001", Some("working"), 1), fresh],
        vec![],
        vec![],
    );
    assert!(retire_older(&host, &ctx(dir.path()), &roles).is_empty());
    assert!(!host
        .calls
        .borrow()
        .iter()
        .any(|c| c.starts_with("claude stop")));
    // A resumed session keeps an old counter but started later: the order disagrees.
    let host = Fake::new(
        vec![
            row(OLD, "routing-0002", Some("working"), 1),
            row(NEW1, "routing-0001", Some("working"), 2),
        ],
        vec![],
        vec![],
    );
    assert!(retire_older(&host, &ctx(dir.path()), &roles).is_empty());
    assert!(host.calls.borrow().is_empty());
}

#[test]
fn a_session_that_stays_live_after_the_stop_is_a_failure_and_an_interactive_one_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let roles = ["routing".to_owned()];
    let mut host = Fake::new(
        vec![
            row(OLD, "routing-0001", Some("working"), 1),
            row(NEW1, "routing-0002", Some("working"), 2),
        ],
        vec![],
        vec![],
    );
    host.unstoppable = vec![OLD];
    let out = retire_older(&host, &ctx(dir.path()), &roles);
    assert_eq!(out[0].retired, Vec::<String>::new());
    assert_eq!(out[0].failed, vec![OLD.to_owned()]);
    let host = Fake::new(
        vec![
            row(OLD, "routing-0001", None, 1),
            row(NEW1, "routing-0002", Some("working"), 2),
        ],
        vec![],
        vec![],
    );
    assert!(retire_older(&host, &ctx(dir.path()), &roles).is_empty());
    assert!(host.calls.borrow().is_empty());
}

#[test]
fn a_session_that_appears_after_a_failed_launch_blocks_the_retry_whatever_its_start_time() {
    let dir = tempfile::tempdir().unwrap();
    let marker = setup(dir.path());
    let host = Fake::new(
        vec![row(OLD, "routing-0001", Some("working"), 1)],
        vec![NEW2],
        vec![],
    );
    host.refusals.borrow_mut().push("PROMPT-STALE one");
    *host.ghost.borrow_mut() = Some(NEW1);
    let Outcome::Failed(why) = successor::run(&host, &ctx(dir.path()), &marker) else {
        panic!("a second session must not be started");
    };
    assert!(why.contains("still live, no retry"), "{why}");
    assert_eq!(host.launches(), 1);
}

#[test]
fn the_pending_record_wins_by_seq_then_ts_and_a_tie_and_mtime_only_without_them() {
    let dir = tempfile::tempdir().unwrap();
    let record = dir.path().join("r.json");
    let pending = dir.path().join("r.pending.json");
    let write = |path: &Path, doc: Value| fs::write(path, doc.to_string()).unwrap();
    let who = || crate::session::policy::load_newest(&record).unwrap()["who"].clone();
    // The record is written last (newer mtime) but carries the lower seq.
    write(&pending, json!({"who": "pending", "seq": 5, "ts": 1}));
    write(&record, json!({"who": "record", "seq": 4, "ts": 9}));
    assert_eq!(who(), "pending");
    write(&record, json!({"who": "record", "seq": 6, "ts": 1}));
    assert_eq!(who(), "record");
    write(&record, json!({"who": "record", "seq": 5, "ts": 1}));
    assert_eq!(who(), "pending");
    write(&record, json!({"who": "record", "seq": 5, "ts": 2}));
    assert_eq!(who(), "record");
    // Neither carries seq: file time decides.
    write(&pending, json!({"who": "pending"}));
    write(&record, json!({"who": "record"}));
    let past = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
    fs::File::options()
        .write(true)
        .open(&record)
        .unwrap()
        .set_modified(past)
        .unwrap();
    assert_eq!(who(), "pending");
}

#[test]
fn a_worker_name_with_a_counter_inside_is_not_a_session_of_the_role() {
    use crate::session::restart::lifecycle::in_role;
    let worker = row(NEW1, "routing-0001-worker-0009", Some("working"), 1);
    assert!(!in_role(&worker, "routing", None));
    assert!(in_role(
        &row(NEW1, "routing-0001", Some("working"), 1),
        "routing",
        None
    ));
    assert!(in_role(
        &row(NEW1, "routing-0001 resumed", Some("working"), 1),
        "routing",
        None
    ));
}

#[test]
fn a_future_dated_attended_marker_counts_as_attended_for_a_stop_and_stays() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("s.attended.json");
    fs::write(&marker, json!({"until": 1.0e12}).to_string()).unwrap();
    let future = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
    fs::File::options()
        .write(true)
        .open(&marker)
        .unwrap()
        .set_modified(future)
        .unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    assert!(crate::session::is_attended_for_stop(&marker, 1800, now));
    assert!(marker.exists());
}
