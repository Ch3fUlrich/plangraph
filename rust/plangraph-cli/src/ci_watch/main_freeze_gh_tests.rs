use super::github::Github;
use super::main_freeze::{Diagnosis, Effects, Kind};
use super::main_freeze_gh::*;
use super::route_or_define;
use super::Task;
use crate::land::main_state::{Answer, Blocking, Failure, State};
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// `CI_WATCH_DELIVER_CMD` is process-wide: the tests that set it take this lock.
pub(super) static ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Recorded GitHub replies for run 5: attempt 1 failed in job 11 whose log names a known flake.
struct Recorded {
    verbs: Vec<(u64, String)>,
    latest: u64,
}

const LOG: &str = "running 1 test\ntest flaky::test ... FAILED\n";

impl Github for Recorded {
    fn pages(&mut self, endpoint: &str, _: Option<&str>) -> Result<Vec<Value>, String> {
        assert!(endpoint.contains("/jobs"));
        Ok(vec![
            json!({"id": 11, "name": "rust", "conclusion": "failure"}),
            json!({"id": 12, "name": "scrub", "conclusion": "success"}),
        ])
    }
    fn page(&mut self, _: &str, _: Option<&str>) -> Result<Vec<Value>, String> {
        Err("unused".into())
    }
    fn log(&mut self, job: u64) -> Result<String, String> {
        assert_eq!(job, 11, "only failed jobs are read");
        Ok(LOG.into())
    }
    fn rerun(&mut self, _: u64) -> Result<(), String> {
        Err("unused".into())
    }
    fn run_verb(&mut self, run: u64, verb: &str) -> Result<(), String> {
        self.verbs.push((run, verb.into()));
        Ok(())
    }
    fn value(&mut self, endpoint: &str) -> Result<Value, String> {
        if endpoint == "actions/runs/5" {
            return Ok(json!({"run_attempt": self.latest}));
        }
        Ok(json!({"status": "completed", "conclusion": "failure"}))
    }
}

fn flakes() -> BTreeMap<String, String> {
    BTreeMap::from([("flaky::test".to_owned(), "plangraph:FLAKE-X".to_owned())])
}

fn red(at: i64) -> Answer {
    let blocking = Blocking {
        run: 5,
        event: "push".into(),
        attempt: 1,
        stalled: false,
        failures: vec![Failure::Suite {
            suite: "rust".into(),
            tests: vec![],
        }],
    };
    Answer {
        tip: "tip".into(),
        state: State::Red {
            blocking: vec![blocking],
        },
        runs: vec![],
        bound_t: 1800,
        at,
    }
}

#[test]
fn the_effects_read_the_recorded_attempt_and_request_one_failed_job_rerun() {
    let dir = tempfile::tempdir().unwrap();
    let mut gh = Recorded {
        verbs: vec![],
        latest: 1,
    };
    let mut fx = GhEffects {
        gh: &mut gh,
        repo: "o/r".into(),
        dir: dir.path(),
        define: |_: &mut Task| Ok(false),
        close: |_: &str| Ok(true),
    };
    assert_eq!(fx.attempts(5).unwrap(), (1, true));
    let d: Diagnosis = fx.diagnose(5, 1);
    assert_eq!(d.tests, vec!["flaky::test".to_owned()]);
    assert!(!d.incomplete);
    fx.request(5, Kind::RerunFailed).unwrap();
    assert_eq!(gh.verbs, vec![(5, "rerun-failed".to_owned())]);
}

#[test]
fn a_pass_reruns_the_flake_once_records_the_budget_and_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let mut gh = Recorded {
        verbs: vec![],
        latest: 1,
    };
    {
        let mut fx = GhEffects {
            gh: &mut gh,
            repo: "o/r".into(),
            dir: dir.path(),
            define: |_: &mut Task| Ok(false),
            close: |_: &str| Ok(true),
        };
        let out = pass(dir.path(), &red(100), &flakes(), &mut fx, 100).unwrap();
        assert!(out.iter().any(|l| l.starts_with("requested RerunFailed")));
    }
    // A restarted watcher reads the persisted pending request: no second request while it is unreconciled.
    let mut fx = GhEffects {
        gh: &mut gh,
        repo: "o/r".into(),
        dir: dir.path(),
        define: |_: &mut Task| Ok(false),
        close: |_: &str| Ok(true),
    };
    pass(dir.path(), &red(200), &flakes(), &mut fx, 200).unwrap();
    assert_eq!(gh.verbs.len(), 1);
}

#[test]
fn a_spent_budget_is_published_for_routing() {
    let dir = tempfile::tempdir().unwrap();
    let mut gh = Recorded {
        verbs: vec![],
        latest: 1,
    };
    let mut fx = GhEffects {
        gh: &mut gh,
        repo: "o/r".into(),
        dir: dir.path(),
        define: |_: &mut Task| Ok(true),
        close: |_: &str| Ok(true),
    };
    let mut a = red(100);
    if let State::Red { blocking } = &mut a.state {
        blocking[0].failures = vec![Failure::Workflow { attempt: 1 }];
    }
    pass(dir.path(), &a, &flakes(), &mut fx, 100).unwrap();
    gh.latest = 2;
    let mut fx = GhEffects {
        gh: &mut gh,
        repo: "o/r".into(),
        dir: dir.path(),
        define: |_: &mut Task| Ok(true),
        close: |_: &str| Ok(true),
    };
    let mut b = red(300);
    if let State::Red { blocking } = &mut b.state {
        blocking[0].attempt = 2;
        blocking[0].failures = vec![Failure::Workflow { attempt: 2 }];
    }
    pass(dir.path(), &b, &flakes(), &mut fx, 300).unwrap();
    let published: Value =
        serde_json::from_slice(&std::fs::read(dir.path().join("alerts.json")).unwrap()).unwrap();
    let alerts = published["alerts"].as_array().unwrap();
    assert!(alerts
        .iter()
        .any(|a| a["kind"] == "recovery_budget_spent" && a["due"] == "routing"));
}

#[test]
fn a_train_failure_reaches_its_recorded_writer_and_defines_no_fix_lane() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("owners.json"),
        json!({"prs": {"7": "batch35"}, "writers": {"batch35": "writer-1"}, "successors": {"writer-1": "writer-2"}}).to_string(),
    )
    .unwrap();
    let script = pg_worker_core::executable_test_support::write_ready_script(
        dir.path(),
        "deliver.sh",
        "#!/bin/sh\n[ \"$#\" -gt 0 ] || exit 0\necho \"$1\" > \"$2.sent\"\n",
    );
    let env = ENV.lock().unwrap();
    std::env::set_var("CI_WATCH_DELIVER_CMD", &script);
    let mut task = Task {
        key: "plangraph:CI-FIX-1".into(),
        head: "pr-7".into(),
        pr: Some(7),
        run_id: 9,
        job: "rust".into(),
        test: "t::fails".into(),
        excerpt: "log tail".into(),
        priority: 10,
        keeper_defined: false,
        keeper_key: None,
        sha: None,
        sightings: vec![],
    };
    let mut keeper_called = false;
    let handled = route_or_define(dir.path(), &mut task, 100, |_| {
        keeper_called = true;
        Ok(true)
    });
    std::env::remove_var("CI_WATCH_DELIVER_CMD");
    drop(env);
    assert!(handled.unwrap() && !keeper_called, "no unassigned fix lane");
    let records = load_failures(dir.path()).unwrap();
    assert_eq!(
        records[0].delivered_to.as_deref(),
        Some("writer-2"),
        "the successor holds the batch"
    );
    let sent = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .find(|e| e.file_name().to_string_lossy().ends_with(".sent"))
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(sent.path()).unwrap().trim(),
        "writer-2"
    );
    // An unowned PR stays in the local ledger. Main still takes the keeper path.
    let mut other = task.clone();
    other.pr = Some(8);
    other.head = "pr-8".into();
    assert!(!route_or_define(dir.path(), &mut other, 100, |_| panic!("PR keeper lane")).unwrap());
    other.pr = None;
    assert!(!route_or_define(dir.path(), &mut other, 100, |_| panic!(
        "unresolved PR keeper lane"
    ))
    .unwrap());
    other.head = "main".into();
    assert!(route_or_define(dir.path(), &mut other, 100, |_| Ok(true)).unwrap());
}

#[test]
fn two_blocking_runs_with_the_same_diagnosis_share_one_fix_task_key() {
    let dir = tempfile::tempdir().unwrap();
    let mut gh = Recorded {
        verbs: vec![],
        latest: 1,
    };
    let fx = GhEffects {
        gh: &mut gh,
        repo: "o/r".into(),
        dir: dir.path(),
        define: |_: &mut Task| Ok(false),
        close: |_: &str| Ok(true),
    };
    let d = Diagnosis {
        tests: vec!["same::test".into()],
        incomplete: false,
        ..Diagnosis::default()
    };
    let (a, b) = (
        fx.fix_task_key(5, 0, &d).unwrap(),
        fx.fix_task_key(6, 0, &d).unwrap(),
    );
    assert_eq!(a, b);
    assert_eq!(
        fx.fix_task_key(5, 1, &d).unwrap(),
        format!("{a}-e1"),
        "a later red episode of the same run gets a new task key"
    );
    assert_eq!(
        a,
        fx.fix_task_key(5, 0, &d).unwrap(),
        "the key is stable across retries"
    );
}

#[test]
fn two_passes_never_send_the_same_record_twice() {
    use super::batch_failure::{Deliver, FailureRecord, Owners};
    use std::sync::{Arc, Mutex};
    #[derive(Clone)]
    struct Counting(Arc<Mutex<Vec<String>>>);
    impl Deliver for Counting {
        fn send(&mut self, _: &str, record: &FailureRecord) -> Result<(), String> {
            self.0.lock().unwrap().push(record.id.clone());
            std::thread::sleep(std::time::Duration::from_millis(150));
            Ok(())
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let owners = Owners {
        prs: [("7".to_owned(), "b".to_owned())].into(),
        writers: [("b".to_owned(), "w1".to_owned())].into(),
        successors: Default::default(),
    };
    let task = Task {
        key: "k".into(),
        head: "pr-7".into(),
        pr: Some(7),
        run_id: 1,
        job: "j".into(),
        test: "t".into(),
        excerpt: "x".into(),
        priority: 10,
        keeper_defined: false,
        keeper_key: None,
        sha: None,
        sightings: vec![],
    };
    update_failures(dir.path(), |records| {
        Ok(super::batch_failure::record_failure(
            records, &owners, &task, 0,
        ))
    })
    .unwrap();
    let sent = Arc::new(Mutex::new(Vec::new()));
    let path = dir.path().to_owned();
    let owners = Arc::new(owners);
    let passes: Vec<_> = (0..2)
        .map(|_| {
            let (p, o, s) = (path.clone(), owners.clone(), sent.clone());
            std::thread::spawn(move || deliver_pending(&p, &o, &mut Counting(s), &|| 10).unwrap())
        })
        .collect();
    for t in passes {
        t.join().unwrap();
    }
    assert_eq!(
        sent.lock().unwrap().len(),
        1,
        "the claim keeps the second pass from sending it again"
    );
    let r = &load_failures(dir.path()).unwrap()[0];
    assert!(r.claim.is_none() && r.delivered_to.as_deref() == Some("w1"));
}

#[test]
fn green_then_red_of_the_same_run_creates_a_new_keeper_item() {
    use std::cell::RefCell;
    use std::rc::Rc;

    let dir = tempfile::tempdir().unwrap();
    let mut gh = Recorded {
        verbs: vec![],
        latest: 1,
    };
    let items = Rc::new(RefCell::new(BTreeMap::<String, (bool, String)>::new()));
    let created: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let cancelled: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let items_d = items.clone();
    let created_d = created.clone();
    let items_c = items.clone();
    let cancelled_c = cancelled.clone();
    let mut fx = GhEffects {
        gh: &mut gh,
        repo: "o/r".into(),
        dir: dir.path(),
        define: move |task: &mut Task| {
            let key = task.keeper_key.clone().unwrap_or_else(|| task.key.clone());
            let marker = format!("[ci-watch-run:{}]", task.run_id);
            let mut store = items_d.borrow_mut();
            if let Some((terminal, desc)) = store.get(&key) {
                if !*terminal || desc.contains(&marker) {
                    task.keeper_key = Some(key);
                    return Ok(true);
                }
            }
            store.insert(key.clone(), (false, marker));
            task.keeper_key = Some(key.clone());
            created_d.borrow_mut().push(key);
            Ok(true)
        },
        close: move |key: &str| {
            if let Some(entry) = items_c.borrow_mut().get_mut(key) {
                entry.0 = true;
            }
            cancelled_c.borrow_mut().push(key.to_owned());
            Ok(true)
        },
    };
    let no_flakes = BTreeMap::new();
    let green = Answer {
        tip: "tip".into(),
        state: State::Green,
        runs: vec![],
        bound_t: 1800,
        at: 200,
    };
    pass(dir.path(), &red(100), &no_flakes, &mut fx, 100).unwrap();
    pass(dir.path(), &green, &no_flakes, &mut fx, 200).unwrap();
    pass(dir.path(), &red(300), &no_flakes, &mut fx, 300).unwrap();
    let base = super::fix_key::fix_key("o/r", "main", "flaky::test");
    let e1 = format!("{base}-e1");
    assert_eq!(*cancelled.borrow(), vec![base.clone()]);
    assert_eq!(*created.borrow(), vec![base, e1]);
}
