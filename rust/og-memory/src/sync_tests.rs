use super::*;
use crate::claude_dir::tests::{project, TempDir};
use crate::io::MockTransport;
use std::cell::Cell;

fn caps() -> Capabilities {
    Capabilities::from_schema(include_str!("../tests/fixtures/memory.pg"))
}
fn mem(body: &str) -> String {
    format!("---\nname: n\nmetadata:\n  type: feedback\n---\n{body}\n")
}
struct Fixture {
    _root: TempDir,
    cfg: Config,
    memory_dir: PathBuf,
}
fn fixture(enabled: bool) -> Fixture {
    let root = TempDir::new("sync");
    let projects = root.0.join("projects");
    let dir = project(
        &projects,
        "/srv/code/plangraph",
        &[("a.md", &mem("one")), ("MEMORY.md", "- [a](a.md)")],
    );
    let cfg = Config {
        root: projects,
        state: root.0.join("state"),
        actor: "scanner@a".into(),
        home: "/srv".into(),
    };
    fs::create_dir_all(&cfg.state).unwrap();
    if enabled {
        set_enabled(&cfg.state, true).unwrap();
    }
    Fixture {
        memory_dir: dir.join("memory"),
        _root: root,
        cfg,
    }
}
fn clock() -> impl Fn() -> u64 {
    let t = Cell::new(1000);
    move || {
        t.set(t.get() + 10);
        t.get()
    }
}
fn ran(outcome: Outcome) -> Manifest {
    match outcome {
        Outcome::Ran { manifest, .. } => manifest,
        other => panic!("expected a run, got {other:?}"),
    }
}

#[test]
fn schedule_is_off_by_default_and_touches_nothing() {
    let f = fixture(false);
    let mut m = Memory::new(MockTransport::default());
    assert!(matches!(
        run(&mut m, &caps(), &f.cfg, clock()).unwrap(),
        Outcome::Disabled
    ));
    assert_eq!((m.transport.reads, m.transport.writes), (0, 0));
    assert!(!f.cfg.state.join("checkpoint.json").exists());
    set_enabled(&f.cfg.state, true).unwrap();
    assert!(enabled(&f.cfg.state));
    set_enabled(&f.cfg.state, false).unwrap();
    set_enabled(&f.cfg.state, false).unwrap();
    assert!(!enabled(&f.cfg.state));
}
#[test]
fn first_run_verifies_and_replay_or_restart_does_no_work() {
    let f = fixture(true);
    let mut m = Memory::new(MockTransport::default());
    let first = ran(run(&mut m, &caps(), &f.cfg, clock()).unwrap());
    assert_eq!((first.counts.verified, first.counts.excluded), (1, 1));
    let writes = m.transport.writes;
    let replay = ran(run(&mut m, &caps(), &f.cfg, clock()).unwrap());
    assert_eq!(replay.counts.inputs, 0);
    assert_eq!(m.transport.writes, writes);
    // A restarted runner reads the checkpoint, not the graph.
    let mut fresh = Memory::new(MockTransport::default());
    ran(run(&mut fresh, &caps(), &f.cfg, clock()).unwrap());
    assert_eq!((fresh.transport.reads, fresh.transport.writes), (0, 0));
    assert!(f.cfg.state.join("last-manifest.json").is_file());
    assert!(f.cfg.state.join("status.json").is_file());
}
#[test]
fn concurrent_scan_is_refused_while_the_lock_is_held() {
    let f = fixture(true);
    let held = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(f.cfg.state.join("lock"))
        .unwrap();
    held.lock().unwrap();
    let mut m = Memory::new(MockTransport::default());
    assert!(matches!(
        run(&mut m, &caps(), &f.cfg, clock()).unwrap(),
        Outcome::Busy
    ));
    assert_eq!(m.transport.reads, 0);
    held.unlock().unwrap();
    ran(run(&mut m, &caps(), &f.cfg, clock()).unwrap());
}
#[test]
fn outage_keeps_the_checkpoint_shows_lag_and_recovers() {
    let f = fixture(true);
    let mut m = Memory::new(MockTransport::default());
    m.transport.outage = true;
    let failed = match run(&mut m, &caps(), &f.cfg, clock()).unwrap() {
        Outcome::Ran {
            manifest,
            lag_seconds,
        } => {
            assert!(lag_seconds > 0);
            manifest
        }
        other => panic!("{other:?}"),
    };
    assert_eq!(
        (failed.counts.transport_failures, failed.exit_code()),
        (1, 1)
    );
    let state = State::load(&f.cfg.state).unwrap();
    assert!(state.checkpoint.is_empty());
    assert_eq!(state.retained("plangraph").len(), 1);
    assert_eq!(state.pending.len(), 1);
    // Transport failures are never exhausted by the retry bound.
    for _ in 0..MAX_ATTEMPTS {
        let again = ran(run(&mut m, &caps(), &f.cfg, clock()).unwrap());
        assert_eq!(again.counts.transport_failures, 1);
    }
    m.transport.outage = false;
    let recovered = ran(run(&mut m, &caps(), &f.cfg, clock()).unwrap());
    assert_eq!(recovered.counts.verified, 1);
    let state = State::load(&f.cfg.state).unwrap();
    assert!(state.pending.is_empty() && state.blocked.is_empty());
}
#[test]
fn secret_edit_never_uploads_and_retries_are_bounded() {
    let f = fixture(true);
    let mut m = Memory::new(MockTransport::default());
    ran(run(&mut m, &caps(), &f.cfg, clock()).unwrap());
    let secret = format!("{}{}", "sk-", "privatevalue123");
    fs::write(f.memory_dir.join("a.md"), mem(&secret)).unwrap();
    let writes = m.transport.writes;
    for attempt in 1..=MAX_ATTEMPTS {
        let manifest = ran(run(&mut m, &caps(), &f.cfg, clock()).unwrap());
        assert_eq!(manifest.counts.retained_blocked, 1, "attempt {attempt}");
        assert_eq!(manifest.exit_code(), 2);
    }
    let after = ran(run(&mut m, &caps(), &f.cfg, clock()).unwrap());
    assert_eq!(
        after.counts.inputs, 0,
        "exhausted content refusals are not retried"
    );
    assert_eq!(m.transport.writes, writes);
    assert!(m.transport.facts[0].envelope.content.contains("one"));
    let state = fs::read_to_string(f.cfg.state.join("blocked.json")).unwrap();
    assert!(!state.contains("privatevalue"));
}
#[test]
fn crash_after_receipt_reconciles_as_duplicate_on_the_next_run() {
    let f = fixture(true);
    let mut m = Memory::new(MockTransport::default());
    let dirs = memory_dirs(&f.cfg.root, &f.cfg.home).unwrap();
    let (files, _) = memory_files(&dirs[0].path).unwrap();
    let written = import_dir(Some(&mut m), &caps(), &dirs[0], &f.cfg.actor, &files, false);
    assert_eq!(written[0].status, Status::Verified);
    let writes = m.transport.writes;
    let next = ran(run(&mut m, &caps(), &f.cfg, clock()).unwrap());
    assert_eq!(next.counts.duplicate, 1);
    assert_eq!(m.transport.writes, writes);
    assert_eq!(State::load(&f.cfg.state).unwrap().checkpoint.len(), 1);
}
#[test]
fn later_files_and_edits_are_picked_up_without_session_action() {
    let f = fixture(true);
    let mut m = Memory::new(MockTransport::default());
    ran(run(&mut m, &caps(), &f.cfg, clock()).unwrap());
    fs::write(f.memory_dir.join("b.md"), mem("two")).unwrap();
    fs::write(f.memory_dir.join("a.md"), mem("one, edited")).unwrap();
    let next = ran(run(&mut m, &caps(), &f.cfg, clock()).unwrap());
    assert_eq!((next.counts.verified, next.counts.supersedes), (2, 1));
    let recall = m.recall("plangraph").unwrap();
    assert_eq!((recall.saved.len(), recall.superseded.len()), (2, 1));
}
#[test]
fn a_directory_without_transcripts_waits_for_its_project_map_entry() {
    let f = fixture(true);
    let lost = f.cfg.root.join("-srv-code-lost").join("memory");
    fs::create_dir_all(&lost).unwrap();
    fs::write(lost.join("c.md"), mem("three")).unwrap();
    let mut m = Memory::new(MockTransport::default());
    for _ in 0..=MAX_ATTEMPTS {
        let manifest = ran(run(&mut m, &caps(), &f.cfg, clock()).unwrap());
        assert_eq!(manifest.counts.retained_blocked, 1);
    }
    let map = serde_json::json!({"-srv-code-lost": "lost"});
    fs::write(f.cfg.state.join(PROJECT_MAP), map.to_string()).unwrap();
    let mapped = ran(run(&mut m, &caps(), &f.cfg, clock()).unwrap());
    assert_eq!(mapped.counts.verified, 1);
    assert_eq!(m.recall("lost").unwrap().saved.len(), 1);
}
