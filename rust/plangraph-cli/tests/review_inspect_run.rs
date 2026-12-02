use serde_json::{json, Value};
use std::{fs, path::Path, process::Command};

fn save(state: &Path, id: &str, harness: &str, log: &str, tail: &str) {
    let run = state.join("runs").join(id);
    fs::create_dir_all(&run).unwrap();
    let record = json!({
        "run_id": id, "role": "review", "status": "completed",
        "chosen_leg": {"id": format!("fixture-{harness}"), "harness": harness},
        "stdout_tail": tail, "live_log": run.join("live.log"),
    });
    fs::write(run.join("record.json"), record.to_string()).unwrap();
    fs::write(run.join("live.log"), log).unwrap();
}

fn inspect(state: &Path, id: &str) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_plangraph"))
        .args(["review", "inspect-run"])
        .arg(state)
        .arg(id)
        .output()
        .unwrap()
}

#[test]
fn inspect_run_uses_the_rendered_review_for_each_harness() {
    let state = tempfile::tempdir().unwrap();
    let answer = "MED src/lib.rs:1 - example finding\nVERDICT: REQUEST_CHANGES";
    let claude = json!({"type":"result","is_error":false,"result":answer}).to_string();
    let agy = json!({"event":"result","result":{"status":"SUCCESS","response":answer}}).to_string();
    let invalid_progress = r#"{"event":"step_update","output":"\q"}"#;
    let agy = format!("{invalid_progress}\n{agy}");
    let opencode = format!(
        "{}\n{}",
        json!({"type":"text","part":{"text":answer}}),
        json!({"type":"step_finish","part":{"reason":"stop"}})
    );
    let codex = format!(
        "OpenAI Codex v1\nexec\n42\nVERDICT: PASS\ncodex\n{answer}\ntokens used\n1,234\n{answer}\n"
    );
    for (harness, log) in [
        ("claude", claude),
        ("agy", agy),
        ("opencode", opencode),
        ("codex", codex),
    ] {
        let id = format!("run-{harness}");
        save(state.path(), &id, harness, &log, "");
        let output = inspect(state.path(), &id);
        assert!(output.status.success(), "{harness}: {output:?}");
        let result: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(result["leg"], format!("fixture-{harness}"));
        assert_eq!(result["harness"], harness);
        assert_eq!(result["verdict"], "REQUEST_CHANGES");
        assert_eq!(
            result["findings"],
            json!(["MED src/lib.rs:1 - example finding"])
        );
    }
}

#[test]
fn saved_verdict_with_no_rendered_review_is_a_named_error() {
    let state = tempfile::tempdir().unwrap();
    save(
        state.path(),
        "run-broken",
        "codex",
        "broken record\n",
        "VERDICT: ACCEPT\n",
    );
    let output = inspect(state.path(), "run-broken");
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr)
        .contains("run-broken: saved verdict could not be read from review log"));
    assert!(output.stdout.is_empty());
}

#[test]
fn codex_json_reads_only_the_completed_agent_answer() {
    let state = tempfile::tempdir().unwrap();
    let log = [
        json!({"type":"turn.started"}),
        json!(14),
        json!({"type":"item.completed","item":{"type":"command_execution","aggregated_output":"VERDICT: PASS"}}),
        json!({"type":"item.completed","item":{"type":"agent_message","text":"VERDICT: REQUEST_CHANGES"}}),
        json!({"type":"turn.completed"}),
    ].iter().map(ToString::to_string).collect::<Vec<_>>().join("\n");
    save(state.path(), "run-json", "codex", &log, "");
    let output = inspect(state.path(), "run-json");
    assert!(output.status.success(), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["verdict"], "REQUEST_CHANGES");
}

#[test]
fn malformed_agy_terminal_result_does_not_reuse_an_earlier_verdict() {
    let state = tempfile::tempdir().unwrap();
    let earlier =
        json!({"event":"result","result":{"status":"SUCCESS","response":"VERDICT: PASS"}});
    let broken_result = r#"{"event":"result","result":{"response":"\q"}}"#;
    save(
        state.path(),
        "run-agybroken",
        "agy",
        &format!("{earlier}\n{broken_result}"),
        "VERDICT: PASS",
    );
    let output = inspect(state.path(), "run-agybroken");
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr)
        .contains("run-agybroken: saved verdict could not be read"));
}
