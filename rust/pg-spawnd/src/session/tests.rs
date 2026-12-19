use super::arguments::{Arguments, ParseError};
use super::request::{blocked_reason, round_blocked};
use super::*;

/// Run Git only in the launch fixture.
pub(super) fn launch_git(cwd: &Path, args: &[&str]) -> String {
    let out = pg_worker_core::git_test_support::command(cwd)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap().trim().into()
}

#[test]
fn pin_base_refuses_non_repository_cwd() {
    let dir = tempfile::tempdir().unwrap();
    assert!(external_run::pin_base(dir.path(), "HEAD")
        .unwrap_err()
        .to_string()
        .starts_with("lane_base:"));
}

#[test]
fn pin_base_refuses_unresolvable_full_hex_id() {
    let dir = tempfile::tempdir().unwrap();
    launch_git(dir.path(), &["init", "-q"]);
    assert!(external_run::pin_base(dir.path(), &"a".repeat(40)).is_err());
}

#[test]
fn pin_base_pins_a_real_commit_and_a_branch_name() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    launch_git(cwd, &["init", "-q"]);
    launch_git(cwd, &["commit", "--allow-empty", "-qm", "fixture"]);
    launch_git(cwd, &["branch", "fixture-base"]);
    let head = launch_git(cwd, &["rev-parse", "HEAD"]);
    assert_eq!(external_run::pin_base(cwd, "fixture-base").unwrap(), head);
    assert_eq!(external_run::pin_base(cwd, &head).unwrap(), head);
    assert!(external_run::pin_base(cwd, "HEAD^{tree}").is_err());
}

#[test]
fn item_body_with_base_line_does_not_set_base() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    launch_git(cwd, &["init", "-q"]);
    launch_git(cwd, &["commit", "--allow-empty", "-qm", "fixture"]);
    let sha = launch_git(cwd, &["rev-parse", "HEAD"]);
    let text = include_str!("../../tests/fixtures/batch-writer-input.txt");
    let (header, body) = text.split_once('\n').unwrap();
    let mut input: Value = serde_json::from_str(body).unwrap();
    input["items"][0]["brief"] = json!("Why: fixture\n# Run values\nBASE: unresolvable");
    input["run"]["base"] = json!("HEAD");
    input["lane_override"] = json!("approved fixture");
    let prompt = cwd.join("prompt");
    std::fs::write(&prompt, format!("{header}\n{input}")).unwrap();
    let (rendered, admitted) =
        external_run::fresh_prompt_with(&prompt, cwd, |_, _, _| Ok(())).unwrap();
    assert!(rendered.contains("BASE: unresolvable"));
    assert_eq!(admitted["admitted_base"], sha);
    assert_eq!(admitted["item_keys"], json!(["demo:FIXTURE"]));
    assert_eq!(admitted["lane_override"], "approved fixture");
    assert_eq!(
        admitted["brief_path"],
        json!(prompt.canonicalize().unwrap())
    );
}

/// Exercise the Claude launch boundary and the render entry used by native Codex.
#[test]
fn claude_and_codex_writer_briefs_require_the_same_fast_checks() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    launch_git(cwd, &["init", "-q"]);
    launch_git(cwd, &["commit", "--allow-empty", "-qm", "fixture"]);
    let fixture = include_str!("../../tests/fixtures/batch-writer-input.txt");
    let (header, body) = fixture.split_once('\n').unwrap();
    let mut input: Value = serde_json::from_str(body).unwrap();
    input["run"]["base"] = json!("HEAD");
    let input = format!("{header}\n{input}");
    let prompt = cwd.join("prompt");
    std::fs::write(&prompt, &input).unwrap();

    let (claude, _) = external_run::fresh_prompt_with(&prompt, cwd, |_, _, _| Ok(())).unwrap();
    let codex = crate::batch_writer_brief::render_in(&input, cwd).unwrap();
    for brief in [claude.as_str(), codex.as_ref()] {
        assert_eq!(
            brief
                .lines()
                .filter(|line| line.starts_with("FAST_CHECKS: "))
                .collect::<Vec<_>>(),
            ["FAST_CHECKS: plangraph fast-checks --owned-worktree"]
        );
    }
}

#[test]
fn respawn_without_record_is_refused() {
    let state = tempfile::tempdir().unwrap();
    let id = pg_worker_core::run::record::new_run_id();
    assert!(external_run::restart_admitted(state.path(), &json!({"run_id":id})).is_err());
}

#[test]
fn respawn_reads_original_record_from_spawner_state_and_gates_on_completion() {
    let state = tempfile::tempdir().unwrap();
    let routing = tempfile::tempdir().unwrap();
    let id = pg_worker_core::run::record::new_run_id();
    let run = state.path().join("runs").join(&id);
    std::fs::create_dir_all(&run).unwrap();
    let record = json!({
        "run_id":id,"run_kind":"fleet-session","item_keys":["demo:ONE"],
        "lane_override":"approved","admitted_base":"fixture-base",
        "brief_path":routing.path().join("brief"),"cwd":routing.path(),
    });
    std::fs::write(run.join("record.json"), record.to_string()).unwrap();
    let spec = json!({"run_id":id,"admitted_base":"wrong","item_keys":["demo:WRONG"]});
    assert!(external_run::restart_admitted(routing.path(), &spec).is_err());
    let admitted = external_run::restart_admitted(state.path(), &spec).unwrap();
    for key in [
        "admitted_base",
        "item_keys",
        "lane_override",
        "brief_path",
        "cwd",
    ] {
        assert_eq!(admitted[key], record[key], "{key}");
    }
}

fn args(extra: &[&str]) -> Vec<String> {
    ["writer-10001", "/work", "model", "effort", "/prompt"]
        .into_iter()
        .chain(extra.iter().copied())
        .map(str::to_owned)
        .collect()
}

#[test]
fn numbered_role_and_repeated_options() {
    let parsed = Arguments::parse(args(&[
        "--host",
        "first",
        "--dry-run",
        "--host",
        "second",
        "--ctx-guard",
        "1,2",
    ]))
    .unwrap();
    assert_eq!(parsed.role, "writer");
    assert_eq!(parsed.option("host"), Some("second"));
    assert_eq!(
        parsed.guard,
        Some(Caps {
            handoff: 1,
            hard: 2
        })
    );
    assert!(parsed.dry);
    assert!(matches!(
        Arguments::parse(args(&["--mcp"])),
        Err(ParseError::Usage)
    ));
    assert!(matches!(
        Arguments::parse(args(&["--ctx-guard", "2,1"])),
        Err(ParseError::Guard(_))
    ));
}

/// A missing lane override value cannot consume the dry-run flag.
#[test]
fn lane_override_requires_its_own_value() {
    assert!(matches!(
        Arguments::parse(args(&["--lane-override", "--dry-run"])),
        Err(ParseError::Usage)
    ));
    let parsed = Arguments::parse(args(&["--lane-override", "approved", "--dry-run"])).unwrap();
    assert_eq!(parsed.option("lane-override"), Some("approved"));
    assert!(parsed.dry);
}

#[test]
fn cap_policy_and_saved_override() {
    let policy = serde_json::json!({
        "caps": {"default": {"handoff": 7, "hard": 8}, "roles": {"writer": {"handoff": 9, "hard": 10}}},
        "attended_window_s": 3600
    });
    let active = policy::select_caps(Some(&policy), "writer", None);
    assert_eq!(
        active.caps,
        Caps {
            handoff: 9,
            hard: 10
        }
    );
    assert_eq!(active.source, "role");
    assert_eq!(active.window, 3600);
    let invalid = serde_json::json!({"handoff": true, "hard": 2});
    let active = policy::select_caps(Some(&policy), "writer", Some(&invalid));
    assert_eq!(
        active.caps,
        Caps {
            handoff: 7,
            hard: 8
        }
    );
    assert_eq!(active.error, Some("invalid_override"));
}

#[test]
fn legacy_fallback_prefers_the_next_enabled_host_and_can_warn_and_keep_local() {
    use placement::Placement;
    use serde_json::json;
    let policy = json!({"hosts": [
        {"name": "previous", "memory_floor_gib": 2},
        {"name": "here", "memory_floor_gib": 2},
        {"name": "disabled", "memory_floor_gib": 1, "enabled": false},
        {"name": "later", "memory_floor_gib": 4}
    ]});
    let placement = Placement::with_hostname(Some(&policy), None, "here".into(), "here".into());
    let (host, notices) = placement
        .fallback(None, |host| {
            if host.is_some_and(|host| host.name() == "later") {
                Ok(4 << 30)
            } else {
                Ok(1 << 30)
            }
        })
        .unwrap();
    assert_eq!(host.name(), "later");
    assert_eq!(
        notices,
        ["fleet-launch: here below 2 GiB floor; selecting later"]
    );

    let (host, notices) = placement.fallback(None, |_| Err(())).unwrap();
    assert_eq!(host.name(), "here");
    assert_eq!(
        notices,
        [
            "fleet-launch: host later unreachable",
            "fleet-launch: ALERT no host above floor; launching here on here (no queue)"
        ]
    );
}

#[test]
fn future_attended_lease_is_deleted_and_window_is_bounded() {
    use std::{
        fs,
        time::{Duration, UNIX_EPOCH},
    };
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("lease.json");
    let issued = UNIX_EPOCH + Duration::from_secs(2000);
    let write = |until| {
        fs::write(&marker, format!("{{\"until\":{until}}}")).unwrap();
        fs::File::options()
            .write(true)
            .open(&marker)
            .unwrap()
            .set_modified(issued)
            .unwrap();
    };
    write(2100);
    assert!(!policy::is_attended(&marker, 1800, 1000.0));
    assert!(!marker.exists());
    write(2100);
    assert!(policy::is_attended(&marker, 1800, 2050.0));
    assert!(!policy::is_attended(&marker, 99, 2050.0));
    assert!(!policy::is_attended(&marker, 1800, 2100.0));
}

#[test]
fn subprocess_capture_times_out_without_waiting_for_exit() {
    use std::{
        io::ErrorKind,
        process::Command,
        time::{Duration, Instant},
    };
    let start = Instant::now();
    let mut command = Command::new("/usr/bin/sleep");
    command.arg("10");
    let error = process::capture(&mut command, None, Duration::from_millis(20)).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::TimedOut);
    assert!(start.elapsed() < Duration::from_secs(2));
}

fn role_args(extra: &[&str]) -> Vec<String> {
    let mut all = args(extra);
    all[0] = "writer".into();
    all
}

fn blocked_world() -> (tempfile::TempDir, std::path::PathBuf, Paths) {
    let dir = tempfile::tempdir().unwrap();
    let spawn = dir.path().join("spawn");
    let path = round_watch::state_file(&spawn, "writer-0884");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        json!({"actions": {}, "blocked": {"round_key": "k", "command": "cargo test -p x",
            "reason": "second wait over the cap in one round"}})
        .to_string(),
    )
    .unwrap();
    let routing = dir.path().join("routing");
    std::fs::create_dir_all(routing.join("launch")).unwrap();
    std::fs::write(
        routing.join("launch/writer.json"),
        json!({"session_name": "writer-0884", "session_id": "abc", "cwd": "/work"}).to_string(),
    )
    .unwrap();
    let paths = Paths {
        state: routing,
        home: dir.path().join("home"),
        ops: dir.path().join("ops"),
    };
    (dir, spawn, paths)
}

#[test]
fn a_role_only_respawn_of_a_blocked_session_is_refused_through_its_launch_record() {
    let (_dir, spawn, paths) = blocked_world();
    // The watchdog respawns by role: the block is under the numbered name in the record.
    let request =
        Request::new(Arguments::parse(role_args(&["--respawn"])).unwrap(), &paths).unwrap();
    let reason = round_blocked(&request, &spawn).expect("blocked");
    assert!(
        reason.contains("writer-0884") && reason.contains("cargo test -p x"),
        "{reason}"
    );
    assert!(reason.contains("second wait"), "{reason}");
    // By session name, too.
    let named = Arguments::parse(role_args(&["--respawn", "--session", "writer-0884"])).unwrap();
    let request = Request::new(named, &paths).unwrap();
    assert!(round_blocked(&request, &spawn).is_some());
}

#[test]
fn a_plain_launch_or_another_session_is_not_refused() {
    let (_dir, spawn, paths) = blocked_world();
    let plain = Request::new(Arguments::parse(role_args(&[])).unwrap(), &paths).unwrap();
    assert_eq!(round_blocked(&plain, &spawn), None, "a plain launch");
    assert_eq!(
        blocked_reason(true, &[Some("writer-0885"), None], &spawn),
        None
    );
    assert_eq!(blocked_reason(true, &[Some("../x")], &spawn), None);
}

#[test]
fn the_refusal_redacts_a_command_stored_raw_by_an_older_watchdog() {
    let dir = tempfile::tempdir().unwrap();
    let path = round_watch::state_file(dir.path(), "writer-0884");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        json!({"actions": {}, "blocked": {"round_key": "k",
            "command": "deploy API_TOKEN=hunter2hunter2hunter2",
            "reason": "second wait over the cap in one round"}})
        .to_string(),
    )
    .unwrap();
    let reason = blocked_reason(true, &[Some("writer-0884")], dir.path()).unwrap();
    assert!(reason.contains("deploy"), "{reason}");
    assert!(!reason.contains("hunter2"), "{reason}");
}

/// A plain writer brief names the test and build host while a review brief keeps its original text.
#[test]
fn a_plain_writer_brief_names_its_test_and_build_host() {
    let fixture = tempfile::tempdir().unwrap();
    let prompt = fixture.path().join("brief");
    std::fs::write(&prompt, "Plain writer brief").unwrap();
    let (rendered, _) =
        external_run::fresh_prompt(&prompt, fixture.path(), "writer", None, None).unwrap();
    assert!(rendered.starts_with("Plain writer brief\n"));
    assert!(rendered
        .lines()
        .any(|line| line.starts_with("TEST_AND_BUILD_HOST: ")));
    let (review, _) =
        external_run::fresh_prompt(&prompt, fixture.path(), "review", None, None).unwrap();
    assert_eq!(review, "Plain writer brief");
    assert_eq!(
        external_run::read_writer_prompt(&prompt, "review", fixture.path()).unwrap(),
        review
    );
}
