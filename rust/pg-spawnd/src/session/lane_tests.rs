use super::{external_run, tests::launch_git};
use serde_json::{json, Value};
use std::path::Path;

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
