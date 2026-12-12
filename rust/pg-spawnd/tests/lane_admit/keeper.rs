use super::{binary, lane_admit_with};
use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    process::{Command, Stdio},
};

/// Reply to the production Keeper request and reject any token supplied as an argument.
fn keeper_admit(answer: &str, card: Value) -> Result<Value, String> {
    let state = tempfile::tempdir().unwrap();
    let token = state.path().join("token");
    fs::write(&token, "fixture-token").unwrap();
    pg_worker_core::executable_test_support::write_ready_script(
        state.path(),
        "curl",
        r#"#!/bin/sh
        for arg do case "$arg" in *fixture-token*) exit 90;; esac; done
        IFS= read -r header || exit 91
        test "$header" = 'header = "Authorization: Bearer fixture-token"' || exit 92
        printf '%s' "$FIXTURE_KEEPER_REPLY"
        "#,
    );
    lane_admit_with(state.path(), "### demo:FREE | fixture\n", card, |cmd| {
        let inherited = std::env::var_os("PATH").unwrap_or_default();
        let paths =
            std::iter::once(state.path().to_owned()).chain(std::env::split_paths(&inherited));
        cmd.env("PATH", std::env::join_paths(paths).unwrap())
            .env("PG_URL", "http://127.0.0.1")
            .env("PG_TOKEN_FILE", token)
            .env("FIXTURE_KEEPER_REPLY", answer);
    })
}

#[test]
fn keeper_open_lane_not_in_local_refs_refuses_naming_it() {
    let error = keeper_admit(r#"{"work_exists":{"lanes":["lane/other"]}}"#, json!({})).unwrap_err();
    assert!(
        error.contains("demo:FREE is held by live lane lane/other (keeper)"),
        "{error}"
    );
}

#[test]
fn keeper_collision_requires_a_reason_and_returns_the_applied_override() {
    let answer = r#"{"work_exists":{"lanes":["lane/other"]}}"#;
    let error = keeper_admit(answer, json!({"lane_override_reason":"  "})).unwrap_err();
    assert!(error.contains("requires a nonblank single-line reason"));
    let card = keeper_admit(
        answer,
        json!({
            "lane_override_reason":"  approved parallel repair  ",
            "lane_override":"untrusted",
        }),
    )
    .unwrap();
    assert_eq!(card["lane_override"], "approved parallel repair");
}

#[test]
fn keeper_unknown_answer_refuses_unless_override() {
    for answer in [
        r#"{"work_exists":{"lanes":null}}"#,
        "invalid JSON",
        r#"{"work_exists":{"lanes":[7]}}"#,
    ] {
        assert!(keeper_admit(answer, json!({}))
            .unwrap_err()
            .starts_with("keeper_lanes_unknown:"));
        let card = keeper_admit(
            answer,
            json!({"lane_override_reason":"deliberate second lane"}),
        )
        .unwrap();
        assert_eq!(card["item_keys"], json!(["demo:FREE"]));
    }
}

#[test]
fn own_branch_is_not_a_collision() {
    let repo = tempfile::tempdir().unwrap();
    assert!(Command::new("git")
        .arg("init")
        .args(["-q", "-b", "lane/self"])
        .arg(repo.path())
        .status()
        .unwrap()
        .success());
    let card = keeper_admit(
        r#"{"work_exists":{"lanes":["lane/self"]}}"#,
        json!({"repo":repo.path()}),
    )
    .unwrap();
    assert_eq!(card["item_keys"], json!(["demo:FREE"]));
}

#[test]
fn token_not_in_argv() {
    let error = keeper_admit(
        r#"{"work_exists":{"lanes":["lane/authenticated"]}}"#,
        json!({}),
    )
    .unwrap_err();
    assert!(error.starts_with("lane_collision:"), "{error}");
}

#[test]
fn no_pg_url_is_local_only() {
    let state = tempfile::tempdir().unwrap();
    let output = Command::new(binary::spawnd())
        .args(["lane-admit", "--state"])
        .arg(state.path())
        .env_remove("PG_URL")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            let request = json!({"prompt":"### demo:FREE | fixture","card":{}});
            child
                .stdin
                .take()
                .unwrap()
                .write_all(request.to_string().as_bytes())?;
            child.wait_with_output()
        })
        .unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("local-only"));
}
