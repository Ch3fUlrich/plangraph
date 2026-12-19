use super::{arguments::Arguments, external_run, tests::launch_git};
use serde_json::{json, Value};
use std::path::Path;

/// Respawn renders a versioned brief against the destination's gate list.
#[test]
fn alpha_regression_respawn_renders_from_the_launch_checkout() {
    let fixture = tempfile::tempdir().unwrap();
    let cwd = fixture.path();
    std::fs::create_dir(cwd.join("tools")).unwrap();
    std::fs::write(
        cwd.join("tools/ci_commit_gate.py"),
        "GATE_PATHS = ('fixture-only/gate',)\n",
    )
    .unwrap();
    let prompt = cwd.join("brief");
    let card = cwd.join("writer.card.md");
    std::fs::write(
        &prompt,
        include_str!("../../tests/fixtures/batch-writer-input.txt"),
    )
    .unwrap();
    std::fs::write(&card, "# Fixture card\n").unwrap();
    std::fs::write(cwd.join("writer.md"), "Fixture handoff\n").unwrap();
    let args = Arguments::parse(
        [
            "writer",
            cwd.to_str().unwrap(),
            "fixture-model",
            "high",
            prompt.to_str().unwrap(),
            "--respawn",
            "--card",
            card.to_str().unwrap(),
        ]
        .map(str::to_owned)
        .to_vec(),
    )
    .unwrap();
    let paths = super::Paths {
        state: cwd.join("state"),
        home: cwd.into(),
        ops: cwd.join("ops"),
    };
    let request = super::Request::new(args, &paths).unwrap();
    let restart = super::restart::prepare(&request, &paths, None)
        .unwrap()
        .unwrap();
    assert!(restart.prompt.contains("fixture-only/gate"));
}

/// Publish a holding run with the same lifecycle code used by a Claude launch.
fn register_fixture(state: &Path, admitted: &Value) -> crate::external_run::Registered {
    let mut record = admitted.clone();
    record["role"] = json!("implement");
    record["run_kind"] = json!("fleet-session");
    record["fleet_session_name"] = json!("writer-fixture");
    crate::external_run::Registered::start(state.to_owned(), record).unwrap()
}

/// Two fresh Claude launches cannot both pass the final admission before publishing a run.
#[test]
fn claude_two_concurrent_launches_of_one_key_admit_one() {
    use std::sync::{Barrier, Mutex};
    let spawner = tempfile::tempdir().unwrap();
    let routing = tempfile::tempdir().unwrap();
    let admitted = json!({"item_keys":["demo:FIXTURE"]});
    let barrier = Barrier::new(2);
    let results = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                barrier.wait();
                let admission = external_run::reserve_with(
                    spawner.path(),
                    routing.path(),
                    &admitted,
                    false,
                    |_, _, _| Ok(false),
                );
                let result = match admission {
                    Ok(Some(_reservation)) => Ok(register_fixture(spawner.path(), &admitted)),
                    Ok(None) => panic!("real admission needs a reservation"),
                    Err(error) => Err(error.to_string()),
                };
                results.lock().unwrap().push(result);
            });
        }
    });
    let results = results.into_inner().unwrap();
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    let refusal = results
        .iter()
        .find_map(|result| result.as_ref().err())
        .unwrap();
    assert!(
        refusal.contains("demo:FIXTURE is held by live lane writer-fixture"),
        "{refusal}"
    );
    assert_eq!(std::fs::read_dir(routing.path()).unwrap().count(), 0);
}

/// Keeper overrides reach the durable run and watchdog restarts recover its ownership.
#[test]
fn claude_override_reason_lands_in_the_record() {
    let spawner = tempfile::tempdir().unwrap();
    let state = spawner.path();
    let admitted = json!({"item_keys":["demo:FIXTURE"], "lane_override":"operator approved"});
    let reservation =
        external_run::reserve_with(state, state, &admitted, false, |keys, _, reason| {
            assert_eq!(keys, ["demo:FIXTURE"]);
            assert_eq!(reason, Some("operator approved"));
            Ok(true)
        })
        .unwrap()
        .unwrap();
    let run = register_fixture(state, &admitted);
    drop(reservation);
    let restarted = external_run::restart_admitted(state, &json!({"run_id":run.id()})).unwrap();
    assert_eq!(restarted, admitted);
}

/// A respawn may carry its own live keys without competing for a fresh reservation.
#[test]
fn claude_restart_is_not_admitted_against_itself() {
    let spawner = tempfile::tempdir().unwrap();
    let state = spawner.path();
    let admitted = json!({"item_keys":["demo:FIXTURE"]});
    let run = register_fixture(state, &admitted);
    let restarted = external_run::restart_admitted(state, &json!({"run_id":run.id()})).unwrap();
    let args = Arguments::parse(
        ["writer", ".", "sonnet", "high", "prompt", "--respawn"]
            .map(str::to_owned)
            .to_vec(),
    )
    .unwrap();
    assert!(external_run::reserve(state, &restarted, &args)
        .unwrap()
        .is_none());
    assert!(!state.join("lane-admission.lock").exists());
}

/// A preview checks the same keys and can run before any spawner state exists.
#[test]
fn claude_dry_run_leaves_no_reservation() {
    let tmp = tempfile::tempdir().unwrap();
    let state = tmp.path().join("state");
    let admitted = json!({"item_keys":["demo:FIXTURE"]});
    assert!(
        external_run::reserve_with(&state, tmp.path(), &admitted, true, |keys, _, _| {
            assert_eq!(keys, ["demo:FIXTURE"]);
            Ok(false)
        })
        .unwrap()
        .is_none()
    );
    assert!(!state.exists());
    assert!(
        external_run::reserve_with(&state, tmp.path(), &admitted, false, |_, _, _| Ok(false))
            .unwrap()
            .is_some()
    );
}

/// Dry-run ownership refusals identify the holding run without reserving anything.
#[test]
fn claude_refusal_names_the_holding_lane() {
    let spawner = tempfile::tempdir().unwrap();
    let state = spawner.path();
    let admitted = json!({"item_keys":["demo:FIXTURE"]});
    let _holding_run = register_fixture(state, &admitted);
    let error = external_run::reserve_with(state, state, &admitted, true, |_, _, _| {
        panic!("a local collision must refuse before consulting Keeper")
    })
    .unwrap_err();
    assert_eq!(
        error.to_string(),
        "lane_collision: demo:FIXTURE is held by live lane writer-fixture (run)"
    );
    assert!(!state.join("lane-admission.lock").exists());
}

#[test]
fn writer_brief_checks_host_lanes_and_requires_an_explicit_keeper_lane_override() {
    let fixture = tempfile::tempdir().unwrap();
    let cwd = fixture.path();
    launch_git(cwd, &["init", "-q"]);
    launch_git(cwd, &["commit", "--allow-empty", "-qm", "fixture"]);
    let (header, body) = include_str!("../../tests/fixtures/batch-writer-input.txt")
        .split_once('\n')
        .unwrap();
    let mut input: Value = serde_json::from_str(body).unwrap();
    input["run"]["base"] = json!("HEAD");
    let prompt = cwd.join("prompt");
    let state = cwd.join("state");
    let holder = state.join("runs/run-holder");
    std::fs::create_dir_all(&holder).unwrap();
    let record_path = holder.join("record.json");
    let live_writer = r#"{"status":"running","role":"implement","item_key":"demo:FIXTURE","fleet_session_name":"writer-fixture"}"#;
    std::fs::write(&record_path, live_writer).unwrap();
    let check = |repo: &Path, keys: &[String], reason: Option<&str>| {
        crate::lane_launch::check_writer_lanes(&state, Some(repo), keys, reason, |_, _, reason| {
            if reason == Some("approved parallel repair") {
                return Ok(true);
            }
            Err(crate::lane_guard::Refusal {
                code: "lane_collision",
                message: "lane_collision: demo:FIXTURE is held by live lane lane/keeper".into(),
            })
        })
        .map(|_| ())
        .map_err(|error| std::io::Error::other(error.message))
    };
    let fresh = |input: &Value| {
        std::fs::write(&prompt, format!("{header}\n{input}")).unwrap();
        external_run::fresh_prompt_with(&prompt, cwd, check)
    };
    let error = fresh(&input).unwrap_err().to_string();
    assert!(error.contains("demo:FIXTURE is held by live lane writer-fixture"));
    std::fs::remove_file(&record_path).unwrap();
    let error = fresh(&input).unwrap_err().to_string();
    assert!(error.contains("demo:FIXTURE is held by live lane lane/keeper"));
    input["lane_override"] = json!("  ");
    let error = fresh(&input).unwrap_err().to_string();
    assert!(error.contains("requires a nonblank single-line reason"));
    input["lane_override"] = json!("approved parallel repair");
    let (_, fields) = fresh(&input).unwrap();
    assert_eq!(fields["lane_override"], "approved parallel repair");
    external_run::recheck_with(cwd, &fields, check).unwrap();
    std::fs::write(&record_path, live_writer).unwrap();
    let error = external_run::recheck_with(cwd, &fields, check)
        .unwrap_err()
        .to_string();
    assert!(error.contains("demo:FIXTURE is held by live lane writer-fixture"));
}
