use super::lifecycle::{row_is_live, Ctx, Host};
use super::shutdown::{boot_resume, pre_shutdown, Resume};
use super::successor::{self, Outcome};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{cell::RefCell, fs, io, path::Path};

const OLD: &str = "11111111-1111-1111-1111-111111111111";
const NEW1: &str = "22222222-2222-2222-2222-222222222222";
const NEW2: &str = "33333333-3333-3333-3333-333333333333";

/// A scripted machine: each launch starts the next id of `starts`; an id in `silent`
/// is listed live but never shows an assistant turn.
struct Fake {
    rows: RefCell<Vec<Value>>,
    starts: RefCell<Vec<&'static str>>,
    silent: Vec<&'static str>,
    mute: bool,
    refusals: RefCell<Vec<&'static str>>,
    attended: Vec<&'static str>,
    handoff_refusal: Option<&'static str>,
    turns: RefCell<Vec<String>>,
    calls: RefCell<Vec<String>>,
    alerts: RefCell<Vec<String>>,
    clock: RefCell<f64>,
}

impl Fake {
    fn new(rows: Vec<Value>, starts: Vec<&'static str>, silent: Vec<&'static str>) -> Self {
        let turns = rows
            .iter()
            .filter_map(|r| r["sessionId"].as_str().map(str::to_owned))
            .collect();
        Self {
            rows: RefCell::new(rows),
            starts: RefCell::new(starts),
            silent,
            mute: false,
            refusals: RefCell::default(),
            attended: Vec::new(),
            handoff_refusal: None,
            turns: RefCell::new(turns),
            calls: RefCell::default(),
            alerts: RefCell::default(),
            clock: RefCell::new(1000.0),
        }
    }
    fn launches(&self) -> usize {
        self.calls
            .borrow()
            .iter()
            .filter(|c| c.contains("--respawn"))
            .count()
    }
}

impl Host for Fake {
    fn roster(&self) -> io::Result<Vec<Value>> {
        Ok(self.rows.borrow().clone())
    }
    fn live(&self, row: &Value) -> bool {
        // Every listed background row has a running worker unless it says `worker: false`.
        let workers = json!({"w": {"pid": 1, "procStart": "7", "sessionId": row["sessionId"]}});
        let row = if row["worker"] == json!(false) {
            json!({"state": "gone"})
        } else {
            row.clone()
        };
        row_is_live(&row, &workers, &|_| Some("7".to_owned()))
    }
    fn run(&self, argv: &[String]) -> io::Result<(i32, String)> {
        self.calls.borrow_mut().push(argv.join(" "));
        if argv.iter().any(|a| a == "--respawn") {
            let id = self.starts.borrow_mut().remove(0);
            self.rows.borrow_mut().push(
                json!({"sessionId": id, "name": "routing-0002", "state": "working",
                "kind": "background", "startedAt": *self.clock.borrow() * 1000.0}),
            );
            if !self.silent.contains(&id) {
                self.turns.borrow_mut().push(id.to_owned());
            }
            if self.mute {
                return Ok((0, "fleet-launch: started-unknown routing\n".to_owned()));
            }
            return Ok((0, format!("fleet-launch: started {id}\n")));
        }
        if argv.get(1).map(String::as_str) == Some("stop") {
            assert_eq!(
                argv[2].len(),
                8,
                "claude stop takes the short job id: {argv:?}"
            );
            for row in self.rows.borrow_mut().iter_mut().filter(|r| {
                r["sessionId"]
                    .as_str()
                    .unwrap()
                    .starts_with(argv[2].as_str())
            }) {
                row["state"] = json!("stopped");
            }
        }
        Ok((0, String::new()))
    }
    fn attended(&self, id: &str, _window_s: u64) -> bool {
        self.attended.contains(&id)
    }
    fn run_captured(&self, argv: &[String]) -> io::Result<(i32, String, String)> {
        if argv.iter().any(|a| a == "--respawn") && !self.refusals.borrow().is_empty() {
            self.calls.borrow_mut().push(argv.join(" "));
            let stderr = self.refusals.borrow_mut().remove(0);
            return Ok((2, String::new(), format!("noise\n{stderr}\n")));
        }
        self.run(argv).map(|(code, out)| (code, out, String::new()))
    }
    fn handoff_check(&self) -> Result<(), String> {
        self.handoff_refusal.map_or(Ok(()), |why| Err(why.into()))
    }
    fn assistant_turn(&self, id: &str) -> bool {
        self.turns.borrow().iter().any(|t| t == id)
    }
    fn alert(&self, line: &str) {
        self.alerts.borrow_mut().push(line.to_owned());
    }
    fn now(&self) -> f64 {
        *self.clock.borrow()
    }
    fn wait(&self, seconds: f64) {
        *self.clock.borrow_mut() += seconds;
    }
}

fn row(id: &str, name: &str, state: Option<&str>, started: u64) -> Value {
    let mut r = json!({"sessionId": id, "id": &id[..8], "name": name, "kind": "background", "startedAt": started});
    if let Some(state) = state {
        r["state"] = json!(state);
    } else {
        r["kind"] = json!("interactive");
        r["status"] = json!("idle");
    }
    r
}

fn ctx(dir: &Path) -> Ctx {
    Ctx {
        state: dir.join("state"),
        launcher: vec!["launcher".into(), "session".into()],
        confirm_s: 30.0,
        step_s: 5.0,
        host: "box".into(),
    }
}

/// A role `routing` with a launch spec, a prompt, a handoff pair and a ready marker.
fn setup(dir: &Path) -> std::path::PathBuf {
    let (launch, work) = (dir.join("state/launch"), dir.join("work"));
    fs::create_dir_all(&launch).unwrap();
    fs::create_dir_all(&work).unwrap();
    fs::write(
        work.join("prompt.md"),
        "Restart from handoff /old.md. Run `resume-digest` first.\n\nrole prompt\n",
    )
    .unwrap();
    fs::write(work.join("h.md"), "snapshot body\n").unwrap();
    fs::write(work.join("h.ready-snapshot.md"), "snapshot body\n").unwrap();
    let spec = json!({"model": "m", "effort": "e", "prompt_file": work.join("prompt.md"),
        "cwd": "/work", "handoff": work.join("h.md"), "host": "box"});
    fs::write(launch.join("routing.json"), spec.to_string()).unwrap();
    let marker = dir.join("marker.json");
    let sha = |text: &str| {
        Sha256::digest(text)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };
    let doc = json!({"session_id": OLD, "handoff": work.join("h.md"), "handoff_sha256": sha("snapshot body\n"),
        "handoff_snapshot": work.join("h.ready-snapshot.md"), "cwd": "/work"});
    fs::write(&marker, doc.to_string()).unwrap();
    marker
}

#[test]
fn ready_starts_the_successor_from_the_snapshot_proves_it_and_stops_the_old_session() {
    let dir = tempfile::tempdir().unwrap();
    let marker = setup(dir.path());
    let host = Fake::new(
        vec![row(OLD, "routing-0001", Some("working"), 1)],
        vec![NEW1],
        vec![],
    );
    let out = successor::run(&host, &ctx(dir.path()), &marker);
    assert_eq!(out, Outcome::Started(NEW1.to_owned()));
    assert_eq!(host.launches(), 1);
    let calls = host.calls.borrow();
    assert!(
        calls[0].contains("routing /work m e") && calls[0].contains("--host box"),
        "{calls:?}"
    );
    assert!(calls
        .iter()
        .any(|c| c == &format!("claude stop {}", &OLD[..8])));
    let restart = fs::read_to_string(dir.path().join("state/launch/routing.restart.md")).unwrap();
    assert!(
        restart.starts_with("Restart from handoff ") && restart.contains("h.ready-snapshot.md")
    );
    assert!(
        restart.contains("`plangraph resume-digest --role routing`"),
        "{restart}"
    );
    assert_eq!(
        restart.matches("Restart from handoff").count(),
        1,
        "{restart}"
    );
    assert!(host.alerts.borrow().is_empty());
}

#[test]
fn a_newer_live_session_of_the_role_means_no_launch() {
    let dir = tempfile::tempdir().unwrap();
    let marker = setup(dir.path());
    let rows = vec![
        row(OLD, "routing-0001", Some("working"), 1),
        row(NEW1, "routing-0002", None, 2),
    ];
    let host = Fake::new(rows, vec![NEW2], vec![]);
    let out = successor::run(&host, &ctx(dir.path()), &marker);
    assert!(
        matches!(&out, Outcome::Skipped(why) if why.contains(NEW1)),
        "{out:?}"
    );
    assert_eq!(host.launches(), 0);
    assert!(host.alerts.borrow().is_empty());
}

#[test]
fn a_stopped_newer_session_does_not_block_the_launch() {
    let dir = tempfile::tempdir().unwrap();
    let marker = setup(dir.path());
    let rows = vec![
        row(OLD, "routing-0001", Some("working"), 1),
        row(NEW1, "routing-0002", Some("stopped"), 2),
    ];
    let host = Fake::new(rows, vec![NEW2], vec![]);
    assert_eq!(
        successor::run(&host, &ctx(dir.path()), &marker),
        Outcome::Started(NEW2.to_owned())
    );
}

#[test]
fn an_unproven_start_is_stopped_and_retried_once() {
    let dir = tempfile::tempdir().unwrap();
    let marker = setup(dir.path());
    let host = Fake::new(
        vec![row(OLD, "routing-0001", Some("working"), 1)],
        vec![NEW1, NEW2],
        vec![NEW1],
    );
    let out = successor::run(&host, &ctx(dir.path()), &marker);
    assert_eq!(out, Outcome::Started(NEW2.to_owned()));
    assert_eq!(host.launches(), 2);
    assert!(host
        .calls
        .borrow()
        .iter()
        .any(|c| c == &format!("claude stop {}", &NEW1[..8])));
    assert!(host.alerts.borrow().is_empty());
}

#[test]
fn two_unproven_starts_raise_exactly_one_alert_and_release_the_stamp() {
    let dir = tempfile::tempdir().unwrap();
    let marker = setup(dir.path());
    let host = Fake::new(
        vec![row(OLD, "routing-0001", Some("working"), 1)],
        vec![NEW1, NEW2],
        vec![NEW1, NEW2],
    );
    let out = successor::run(&host, &ctx(dir.path()), &marker);
    assert!(matches!(out, Outcome::Failed(_)));
    assert_eq!(host.launches(), 2, "retry once, never more");
    assert_eq!(host.alerts.borrow().len(), 1);
    assert!(!dir
        .path()
        .join("state/role-locks/routing.last.json")
        .exists());
    assert!(
        !host
            .calls
            .borrow()
            .iter()
            .any(|c| c == &format!("claude stop {}", &OLD[..8])),
        "old session kept"
    );
}

#[test]
fn a_second_ready_for_the_same_handoff_inside_the_quiet_window_launches_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let marker = setup(dir.path());
    let host = Fake::new(
        vec![row(OLD, "routing-0001", Some("working"), 1)],
        vec![NEW1, NEW2],
        vec![],
    );
    assert!(matches!(
        successor::run(&host, &ctx(dir.path()), &marker),
        Outcome::Started(_)
    ));
    // The old session is listed live again (a stop that has not landed yet).
    host.rows.borrow_mut()[0]["state"] = json!("working");
    host.rows.borrow_mut()[1]["state"] = json!("stopped");
    assert!(matches!(
        successor::run(&host, &ctx(dir.path()), &marker),
        Outcome::Skipped(_)
    ));
    assert_eq!(host.launches(), 1);
}

#[test]
fn no_launch_spec_alerts_once_and_launches_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let marker = setup(dir.path());
    fs::remove_file(dir.path().join("state/launch/routing.json")).unwrap();
    let host = Fake::new(
        vec![row(OLD, "routing-0001", Some("working"), 1)],
        vec![NEW1],
        vec![],
    );
    assert!(matches!(
        successor::run(&host, &ctx(dir.path()), &marker),
        Outcome::Failed(_)
    ));
    assert_eq!((host.launches(), host.alerts.borrow().len()), (0, 1));
}

fn roles() -> Vec<String> {
    vec!["routing".to_owned()]
}

#[test]
fn pre_shutdown_writes_a_fresh_pair_for_each_live_required_role_only() {
    let dir = tempfile::tempdir().unwrap();
    setup(dir.path());
    let work = dir.path().join("work");
    let card = "# routing card · routing-0001 · 2026-12-10T10:00Z\n## Goal\n- g\n## Keeper\n- none\n## Done\n- none\n\
## In flight\n- none\n## Planned\n- none\n## Open\n- none\n## Traps\n- none\n## Drill-down\n- none\n";
    fs::write(work.join("h.card.md"), card).unwrap();
    let rows = vec![
        row(OLD, "routing-0001", Some("working"), 1),
        row(NEW1, "plan-order-0003", Some("working"), 2),
    ];
    let mut host = Fake::new(rows, vec![], vec![]);
    host.clock = RefCell::new(1_796_900_000.0);
    let done = pre_shutdown(
        &host,
        &ctx(dir.path()),
        &["routing".into(), "plan-order".into(), "absent".into()],
    );
    assert_eq!(done.len(), 2);
    let handoff = done[0].1.as_ref().unwrap();
    assert!(
        handoff.starts_with(&work)
            && handoff
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("shutdown-routing-")
    );
    assert!(fs::read_to_string(handoff)
        .unwrap()
        .contains("snapshot body"));
    let card = fs::read_to_string(handoff.with_extension("card.md")).unwrap();
    assert!(
        card.starts_with("# routing card · routing-0001 · 2026-"),
        "{card}"
    );
    assert!(
        card.contains("pre-shutdown hook") && !card.contains("## Traps\n- none"),
        "{card}"
    );
    assert_eq!(card.matches("\n## ").count(), 8, "eight sections kept");
    // The role without a spec still gets a pair, in the state directory, in the fixed format.
    let other = done[1].1.as_ref().unwrap();
    assert!(other.starts_with(dir.path().join("state/shutdown/plan-order")));
    assert_eq!(
        fs::read_to_string(other.with_extension("card.md"))
            .unwrap()
            .matches("## ")
            .count(),
        8
    );
}

#[test]
fn boot_resume_starts_a_dead_role_once_per_boot_from_the_shutdown_pair() {
    let dir = tempfile::tempdir().unwrap();
    setup(dir.path());
    let live = Fake::new(
        vec![row(OLD, "routing-0001", Some("working"), 1)],
        vec![],
        vec![],
    );
    pre_shutdown(&live, &ctx(dir.path()), &roles());
    let rows = vec![row(OLD, "routing-0001", Some("stopped"), 1)];
    let host = Fake::new(rows, vec![NEW1, NEW2], vec![]);
    assert_eq!(
        boot_resume(&host, &ctx(dir.path()), "routing", "boot-a"),
        Resume::Started(NEW1.to_owned())
    );
    let restart = fs::read_to_string(dir.path().join("state/launch/routing.restart.md")).unwrap();
    assert!(
        restart.contains("shutdown-"),
        "starts from the shutdown pair: {restart}"
    );
    // The same boot never resumes twice, even when the session died again.
    host.rows
        .borrow_mut()
        .iter_mut()
        .for_each(|r| r["state"] = json!("stopped"));
    assert!(matches!(
        boot_resume(&host, &ctx(dir.path()), "routing", "boot-a"),
        Resume::Skipped(_)
    ));
    assert_eq!(host.launches(), 1);
    // The next boot may resume again.
    fs::remove_file(dir.path().join("state/role-locks/routing.last.json")).unwrap();
    assert_eq!(
        boot_resume(&host, &ctx(dir.path()), "routing", "boot-b"),
        Resume::Started(NEW2.to_owned())
    );
}

#[test]
fn boot_resume_leaves_a_live_role_a_stopped_role_and_an_empty_record_alone() {
    let dir = tempfile::tempdir().unwrap();
    setup(dir.path());
    let host = Fake::new(vec![row(OLD, "routing-0001", None, 1)], vec![NEW1], vec![]);
    assert!(
        matches!(
            boot_resume(&host, &ctx(dir.path()), "routing", "b"),
            Resume::Skipped(_)
        ),
        "interactive counts as live"
    );
    host.rows.borrow_mut()[0]["state"] = json!("stopped");
    host.rows.borrow_mut()[0]["kind"] = json!("background");
    host.rows.borrow_mut()[0]
        .as_object_mut()
        .unwrap()
        .remove("status");
    host.turns.borrow_mut().clear(); // an empty respawn record: no assistant turn
    let out = boot_resume(&host, &ctx(dir.path()), "routing", "b");
    assert!(matches!(out, Resume::Failed(_)), "{out:?}");
    assert_eq!((host.launches(), host.alerts.borrow().len()), (0, 1));
    let stopped = dir.path().join("state/stopped-roles");
    fs::create_dir_all(&stopped).unwrap();
    fs::write(stopped.join("routing.json"), "{}").unwrap();
    assert!(matches!(
        boot_resume(&host, &ctx(dir.path()), "routing", "b2"),
        Resume::Skipped(_)
    ));
}

#[test]
fn boot_resume_takes_the_newest_real_session_not_the_newest_row() {
    let dir = tempfile::tempdir().unwrap();
    setup(dir.path());
    let rows = vec![
        row(OLD, "routing-0001", Some("stopped"), 1),
        row(NEW1, "routing-0002", Some("stopped"), 2),
    ];
    let host = Fake::new(rows, vec![NEW2], vec![]);
    host.turns.borrow_mut().retain(|t| t != NEW1); // the newer row is an empty record
    assert_eq!(
        boot_resume(&host, &ctx(dir.path()), "routing", "b"),
        Resume::Started(NEW2.to_owned())
    );
    let record: Value = serde_json::from_slice(
        &fs::read(dir.path().join("state/boot-resume/routing.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(record["from"], OLD);
}

#[test]
fn terminal_states_of_the_listing_are_not_live() {
    let dir = tempfile::tempdir().unwrap();
    setup(dir.path());
    for state in [
        "done",
        "finished",
        "stopped",
        "cancelled",
        "failed",
        "crashed",
    ] {
        let rows = vec![row(OLD, "routing-0001", Some(state), 1)];
        let host = Fake::new(rows, vec![NEW1], vec![]);
        let out = boot_resume(&host, &ctx(dir.path()), "routing", state);
        assert_eq!(out, Resume::Started(NEW1.to_owned()), "{state}");
        fs::remove_file(dir.path().join("state/role-locks/routing.last.json")).unwrap();
    }
}

#[test]
fn an_older_live_session_of_the_role_also_blocks_the_successor() {
    let dir = tempfile::tempdir().unwrap();
    let marker = setup(dir.path());
    let rows = vec![
        row(OLD, "routing-0002", Some("working"), 2000),
        row(NEW1, "routing-0001", None, 1000),
    ];
    let host = Fake::new(rows, vec![NEW2], vec![]);
    let out = successor::run(&host, &ctx(dir.path()), &marker);
    assert!(
        matches!(&out, Outcome::Skipped(why) if why.contains(NEW1)),
        "{out:?}"
    );
    assert_eq!(host.launches(), 0);
}

#[test]
fn an_edited_snapshot_falls_back_to_the_original_and_two_bad_files_launch_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let marker = setup(dir.path());
    let work = dir.path().join("work");
    fs::write(work.join("h.ready-snapshot.md"), "corrupted\n").unwrap();
    let host = Fake::new(
        vec![row(OLD, "routing-0001", Some("working"), 1)],
        vec![NEW1],
        vec![],
    );
    assert_eq!(
        successor::run(&host, &ctx(dir.path()), &marker),
        Outcome::Started(NEW1.to_owned())
    );
    let restart = fs::read_to_string(dir.path().join("state/launch/routing.restart.md")).unwrap();
    assert!(
        restart.starts_with("Restart from handoff ") && restart.contains("/h.md."),
        "{restart}"
    );
    // Both files differ from the recorded hash: no launch and one alert.
    fs::write(work.join("h.md"), "also edited\n").unwrap();
    let host = Fake::new(
        vec![row(OLD, "routing-0001", Some("working"), 1)],
        vec![NEW2],
        vec![],
    );
    let out = successor::run(&host, &ctx(dir.path()), &marker);
    assert!(matches!(out, Outcome::Failed(_)));
    assert_eq!((host.launches(), host.alerts.borrow().len()), (0, 1));
}

#[test]
fn shutdown_pairs_of_two_roles_in_one_directory_do_not_overwrite_each_other() {
    let dir = tempfile::tempdir().unwrap();
    setup(dir.path());
    let launch = dir.path().join("state/launch");
    let spec = fs::read_to_string(launch.join("routing.json")).unwrap();
    fs::write(launch.join("plan-order.json"), spec).unwrap();
    let rows = vec![
        row(OLD, "routing-0001", Some("working"), 1),
        row(NEW1, "plan-order-0003", Some("working"), 2),
    ];
    let host = Fake::new(rows, vec![], vec![]);
    let done = pre_shutdown(
        &host,
        &ctx(dir.path()),
        &["routing".into(), "plan-order".into()],
    );
    let paths: Vec<_> = done
        .iter()
        .map(|(_, r)| r.as_ref().unwrap().clone())
        .collect();
    assert_ne!(paths[0], paths[1]);
    assert!(paths
        .iter()
        .all(|p| p.is_file() && p.with_extension("card.md").is_file()));
}

#[test]
fn a_shutdown_pair_older_than_the_newest_real_session_is_not_the_source() {
    let dir = tempfile::tempdir().unwrap();
    setup(dir.path());
    let live = Fake::new(
        vec![row(OLD, "routing-0001", Some("working"), 1)],
        vec![],
        vec![],
    );
    pre_shutdown(&live, &ctx(dir.path()), &roles());
    // A later session of the role started after that pair was written and then died.
    let started = 1_900_000_000_000u64;
    let host = Fake::new(
        vec![row(NEW1, "routing-0002", Some("stopped"), started)],
        vec![NEW2],
        vec![],
    );
    assert_eq!(
        boot_resume(&host, &ctx(dir.path()), "routing", "b"),
        Resume::Started(NEW2.to_owned())
    );
    let restart = fs::read_to_string(dir.path().join("state/launch/routing.restart.md")).unwrap();
    assert!(
        restart.contains("/h.md."),
        "starts from the spec handoff: {restart}"
    );
}

#[test]
fn a_background_row_is_live_only_with_a_running_worker_of_the_same_process() {
    let row = json!({"id": "aaaaaaaa", "sessionId": OLD, "state": "working"});
    let alive = |_: i64| Some("7".to_owned());
    let workers = json!({"aaaaaaaa": {"pid": 5, "procStart": "7"}});
    assert!(row_is_live(&row, &workers, &alive));
    assert!(
        !row_is_live(&row, &json!({}), &alive),
        "no worker: a dead daemon record"
    );
    assert!(!row_is_live(&row, &workers, &|_| None), "worker pid gone");
    assert!(
        !row_is_live(&row, &workers, &|_| Some("8".to_owned())),
        "pid reused by another process"
    );
    let by_session = json!({"zzzz": {"pid": 5, "procStart": "7", "sessionId": OLD}});
    assert!(
        row_is_live(&row, &by_session, &alive),
        "found by session id"
    );
    assert!(!row_is_live(
        &json!({"id": "aaaaaaaa", "state": "stopped"}),
        &workers,
        &alive
    ));
    assert!(row_is_live(
        &json!({"status": "idle", "state": "waiting"}),
        &json!({}),
        &alive
    ));
    assert!(!row_is_live(
        &json!({"status": "idle", "state": "done"}),
        &json!({}),
        &alive
    ));
}

#[test]
fn a_dead_daemon_record_of_the_role_does_not_block_a_launch() {
    let dir = tempfile::tempdir().unwrap();
    setup(dir.path());
    let mut stale = row(OLD, "routing-0001", Some("working"), 1);
    stale["worker"] = json!(false);
    let host = Fake::new(vec![stale], vec![NEW1], vec![]);
    assert_eq!(
        boot_resume(&host, &ctx(dir.path()), "routing", "b"),
        Resume::Started(NEW1.to_owned())
    );
}

#[test]
fn a_renamed_or_resumed_session_of_the_role_still_blocks_a_launch() {
    let dir = tempfile::tempdir().unwrap();
    let marker = setup(dir.path());
    let rows = vec![
        row(OLD, "routing-0001", Some("working"), 1),
        row(NEW1, "routing-0007 (resumed)", Some("working"), 2),
    ];
    let host = Fake::new(rows, vec![NEW2], vec![]);
    let out = successor::run(&host, &ctx(dir.path()), &marker);
    assert!(
        matches!(&out, Outcome::Skipped(why) if why.contains(NEW1)),
        "{out:?}"
    );
    // The session the launch record names counts even under a title-hook rename.
    let mut spec: Value =
        serde_json::from_slice(&fs::read(dir.path().join("state/launch/routing.json")).unwrap())
            .unwrap();
    spec["session_id"] = json!(NEW2);
    fs::write(
        dir.path().join("state/launch/routing.json"),
        spec.to_string(),
    )
    .unwrap();
    let rows = vec![
        row(OLD, "routing-0001", Some("working"), 1),
        row(NEW2, "renamed by a title hook", Some("working"), 2),
    ];
    let host = Fake::new(rows, vec![NEW1], vec![]);
    assert!(matches!(
        successor::run(&host, &ctx(dir.path()), &marker),
        Outcome::Skipped(_)
    ));
    assert_eq!(host.launches(), 0);
}

#[test]
fn a_deliberately_stopped_role_is_not_relaunched_by_a_ready_that_raced_the_stop() {
    let dir = tempfile::tempdir().unwrap();
    let marker = setup(dir.path());
    let stopped = dir.path().join("state/stopped-roles");
    fs::create_dir_all(&stopped).unwrap();
    fs::write(stopped.join("routing.json"), "{}").unwrap();
    let host = Fake::new(
        vec![row(OLD, "routing-0001", Some("working"), 1)],
        vec![NEW1],
        vec![],
    );
    assert!(matches!(
        successor::run(&host, &ctx(dir.path()), &marker),
        Outcome::Skipped(_)
    ));
    assert_eq!(host.launches(), 0);
}

#[test]
fn a_missing_spec_handoff_alerts_before_the_boot_record_is_written() {
    let dir = tempfile::tempdir().unwrap();
    setup(dir.path());
    fs::remove_file(dir.path().join("work/h.md")).unwrap();
    let host = Fake::new(
        vec![row(OLD, "routing-0001", Some("stopped"), 1)],
        vec![NEW1],
        vec![],
    );
    let out = boot_resume(&host, &ctx(dir.path()), "routing", "b");
    assert!(matches!(out, Resume::Failed(_)), "{out:?}");
    assert_eq!((host.launches(), host.alerts.borrow().len()), (0, 1));
    assert!(!dir.path().join("state/boot-resume/routing.json").exists());
}

#[test]
fn the_shutdown_card_points_its_declared_handoff_at_the_fresh_handoff() {
    let dir = tempfile::tempdir().unwrap();
    setup(dir.path());
    let work = dir.path().join("work");
    let card = format!(
        "# routing card · routing-0001 · 2026-12-10T10:00Z\n## Goal\n- g\n## Keeper\n- none\n## Done\n- none\n## In flight\n- none\n## Planned\n- none\n## Open\n- none\n## Traps\n- none\n## Drill-down\n- handoff {}\n",
        work.join("h.md").display()
    );
    // The role's card is named by the launch spec, not the sibling of the handoff.
    fs::write(work.join("role.card.md"), card).unwrap();
    let launch = dir.path().join("state/launch/routing.json");
    let mut spec: Value = serde_json::from_slice(&fs::read(&launch).unwrap()).unwrap();
    spec["card"] = json!(work.join("role.card.md"));
    fs::write(&launch, spec.to_string()).unwrap();
    let host = Fake::new(
        vec![row(OLD, "routing-0001", Some("working"), 1)],
        vec![],
        vec![],
    );
    let done = pre_shutdown(&host, &ctx(dir.path()), &roles());
    let handoff = done[0].1.as_ref().unwrap();
    let text = fs::read_to_string(handoff.with_extension("card.md")).unwrap();
    assert!(
        text.contains(&format!("- handoff {}", handoff.display())),
        "{text}"
    );
    assert!(!text.contains("h.md\n"), "{text}");
}

#[test]
fn a_launch_without_an_id_that_left_a_live_session_is_never_retried() {
    let dir = tempfile::tempdir().unwrap();
    let marker = setup(dir.path());
    let mut host = Fake::new(
        vec![row(OLD, "routing-0001", Some("working"), 1)],
        vec![NEW1, NEW2],
        vec![],
    );
    host.mute = true;
    // The ready session counts as the one being replaced; the unparsed launch started NEW1.
    let out = successor::run(&host, &ctx(dir.path()), &marker);
    assert!(
        matches!(&out, Outcome::Failed(why) if why.contains("no retry")),
        "{out:?}"
    );
    assert_eq!((host.launches(), host.alerts.borrow().len()), (1, 1));
}

#[test]
fn a_resumed_ready_session_finds_its_role_by_the_counter_prefix_and_by_the_launch_record() {
    let dir = tempfile::tempdir().unwrap();
    let marker = setup(dir.path());
    let host = Fake::new(
        vec![row(OLD, "routing-0001 (resumed)", Some("working"), 1)],
        vec![NEW1],
        vec![],
    );
    assert_eq!(
        successor::run(&host, &ctx(dir.path()), &marker),
        Outcome::Started(NEW1.to_owned())
    );
    // A title-hook rename keeps no prefix: the launch record names the session.
    let dir = tempfile::tempdir().unwrap();
    let marker = setup(dir.path());
    let launch = dir.path().join("state/launch/routing.json");
    let mut spec: Value = serde_json::from_slice(&fs::read(&launch).unwrap()).unwrap();
    spec["session_id"] = json!(OLD);
    fs::write(&launch, spec.to_string()).unwrap();
    let host = Fake::new(
        vec![row(OLD, "fix the planner", Some("working"), 1)],
        vec![NEW2],
        vec![],
    );
    assert_eq!(
        successor::run(&host, &ctx(dir.path()), &marker),
        Outcome::Started(NEW2.to_owned())
    );
}

#[test]
fn a_role_placed_on_another_host_is_not_resumed_here() {
    let dir = tempfile::tempdir().unwrap();
    setup(dir.path());
    let launch = dir.path().join("state/launch/routing.json");
    let mut spec: Value = serde_json::from_slice(&fs::read(&launch).unwrap()).unwrap();
    spec["host"] = json!("other-seat");
    fs::write(&launch, spec.to_string()).unwrap();
    let host = Fake::new(
        vec![row(OLD, "routing-0001", Some("stopped"), 1)],
        vec![NEW1],
        vec![],
    );
    let out = boot_resume(&host, &ctx(dir.path()), "routing", "b");
    assert!(
        matches!(&out, Resume::Skipped(why) if why.contains("another host")),
        "{out:?}"
    );
    assert_eq!(host.launches(), 0);
    // The same machine under its fully qualified name is local.
    spec["host"] = json!("box");
    fs::write(&launch, spec.to_string()).unwrap();
    assert_eq!(
        boot_resume(&host, &ctx(dir.path()), "routing", "b"),
        Resume::Started(NEW1.to_owned())
    );
}

#[test]
fn a_held_role_lock_is_busy_and_an_unusable_lock_directory_is_an_io_error() {
    use super::lifecycle::{lock_role, LockError};
    let dir = tempfile::tempdir().unwrap();
    let held = lock_role(dir.path(), "routing").unwrap();
    assert!(matches!(
        lock_role(dir.path(), "routing"),
        Err(LockError::Busy)
    ));
    drop(held);
    assert!(lock_role(dir.path(), "routing").is_ok());
    fs::write(dir.path().join("blocked"), "").unwrap();
    assert!(matches!(
        lock_role(&dir.path().join("blocked"), "routing"),
        Err(LockError::Io(_))
    ));
}

#[test]
fn the_shared_coding_host_is_local_under_its_kernel_names() {
    use super::lifecycle::spec_host_is_local;
    let shared = ["coding", "vm"].join(".");
    let spec = json!({ "host": shared });
    assert!(spec_host_is_local(&spec, "code"));
    assert!(spec_host_is_local(&spec, "coding"));
    assert!(!spec_host_is_local(&spec, "elsewhere"));
    assert!(spec_host_is_local(&json!({"host": "box"}), "box"));
    assert!(!spec_host_is_local(&json!({"host": "box.d1"}), "box"));
}

/// A refused handoff leaves the session live and permits a retry after acknowledgment.
#[test]
fn ready_refuses_unacknowledged_friction_before_launching() {
    let dir = tempfile::tempdir().unwrap();
    let marker = setup(dir.path());
    let ctx = ctx(dir.path());
    let mut host = Fake::new(
        vec![row(OLD, "routing-0001", Some("working"), 1)],
        vec![NEW1],
        vec![],
    );
    host.handoff_refusal = Some("unacknowledged friction fixture");
    assert!(
        matches!(successor::run(&host, &ctx, &marker), Outcome::Failed(reason)
        if reason.contains("unacknowledged friction fixture"))
    );
    assert_eq!(host.launches(), 0);
    assert_eq!(host.rows.borrow()[0]["state"], "working");
    host.handoff_refusal = None;
    assert_eq!(
        successor::run(&host, &ctx, &marker),
        Outcome::Started(NEW1.into())
    );
}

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
        super::lifecycle::launch_spec(&dir.path().join("state"), "routing").unwrap()["model"],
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
    use super::retire::retire_older;
    let dir = tempfile::tempdir().unwrap();
    let roles = ["routing".to_owned()];
    let stopped = |host: &Fake| -> Vec<String> {
        host.calls
            .borrow()
            .iter()
            .filter(|c| c.starts_with("claude stop"))
            .cloned()
            .collect()
    };
    // Older and newest both live with turns: the older one is stopped, the newest never.
    let mut host = Fake::new(
        vec![
            row(OLD, "routing-0001", Some("working"), 1),
            row(NEW1, "routing-0002", Some("working"), 2),
        ],
        vec![],
        vec![],
    );
    let out = retire_older(&host, &ctx(dir.path()), &roles);
    assert_eq!(out, vec![("routing".to_owned(), vec![OLD.to_owned()])]);
    assert_eq!(stopped(&host), [format!("claude stop {}", &OLD[..8])]);
    // The owner typed into the older one: it stays.
    host = Fake::new(
        vec![
            row(OLD, "routing-0001", Some("working"), 1),
            row(NEW1, "routing-0002", Some("working"), 2),
        ],
        vec![],
        vec![],
    );
    host.attended = vec![OLD];
    assert!(retire_older(&host, &ctx(dir.path()), &roles).is_empty());
    assert!(stopped(&host).is_empty());
    // A newer session without an assistant turn retires nothing; a lone session stays.
    let host = Fake::new(
        vec![
            row(OLD, "routing-0001", Some("working"), 1),
            row(NEW1, "routing-0002", Some("working"), 2),
        ],
        vec![],
        vec![],
    );
    host.turns.borrow_mut().retain(|t| t != NEW1);
    assert!(retire_older(&host, &ctx(dir.path()), &roles).is_empty());
    let lone = Fake::new(
        vec![row(OLD, "routing-0001", Some("working"), 1)],
        vec![],
        vec![],
    );
    assert!(retire_older(&lone, &ctx(dir.path()), &roles).is_empty());
    // A role outside the required list is never touched.
    let other = Fake::new(
        vec![
            row(OLD, "review-0001", Some("working"), 1),
            row(NEW1, "review-0002", Some("working"), 2),
        ],
        vec![],
        vec![],
    );
    assert!(retire_older(&other, &ctx(dir.path()), &roles).is_empty());
    assert!(stopped(&other).is_empty());
}
