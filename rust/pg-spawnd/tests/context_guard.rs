use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

#[path = "../../test_support/python.rs"]
mod test_python;

/// Exercise the guard entry point without agent metadata in the hook payload.
#[test]
fn post_tool_context_ignores_sidechain_usage() {
    let state = tempfile::tempdir().unwrap();
    let transcript = state.path().join("transcript.jsonl");
    let hook = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/hooks/context_guard.py");
    let invoke = |rows: &str| {
        std::fs::write(&transcript, rows).unwrap();
        let mut child = test_python::command()
            .arg(&hook)
            .current_dir(state.path())
            .env("HOME", state.path())
            .env("USERPROFILE", state.path())
            .env("XDG_STATE_HOME", state.path())
            .env("AUTOOS_CTX_HANDOFF", "270000")
            .env("AUTOOS_CTX_HARD", "300000")
            .env(
                "PLANGRAPH_TEST_FLEET_SPAWND",
                env!("CARGO_BIN_EXE_pg-spawnd"),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let payload = serde_json::json!({
            "hook_event_name": "PostToolUse",
            "transcript_path": transcript,
            "session_id": "fixture",
            "cwd": state.path(),
        });
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap()
    };
    let sidechain =
        r#"{"type":"assistant","isSidechain":true,"message":{"usage":{"input_tokens":390000}}}"#;
    let main = r#"{"type":"assistant","isSidechain":false,"message":{"usage":{"input_tokens":300000,"cache_read_input_tokens":9000,"cache_creation_input_tokens":1000}}}"#;
    assert_eq!(invoke(sidechain), "");
    assert!(invoke(&format!("{main}\n{sidechain}")).contains("HARD-CAP ctx=310k"));
}

/// A transcript record older than the bounded tail cannot supply the fill.
#[test]
fn context_usage_only_reads_the_bounded_tail() {
    let state = tempfile::tempdir().unwrap();
    let transcript = state.path().join("transcript.jsonl");
    let main = r#"{"type":"assistant","message":{"usage":{"input_tokens":310000}}}"#;
    let invalid = r#"{"type":"assistant","message":{"usage":{"input_tokens":true}}}"#;
    let read = |rows: &str| {
        std::fs::write(&transcript, rows).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_pg-spawnd"))
            .arg("context-usage")
            .arg(&transcript)
            .output()
            .unwrap();
        assert!(output.status.success());
        serde_json::from_slice::<Option<u64>>(&output.stdout).unwrap()
    };
    assert_eq!(read(&format!("{main}\n{invalid}")), Some(310000));
    let padding = " ".repeat(256 * 1024);
    assert_eq!(read(&format!("{main}\n{padding}\n{invalid}")), None);
}
