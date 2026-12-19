#![cfg(unix)]
//! `pg-spawnd steps` runs a JSON plan from stdin with no shell and exits with its code.
use std::{
    io::Write,
    process::{Command, Stdio},
};

#[path = "../../test_support/python.rs"]
mod test_python;

fn steps(plan: &str) -> (Option<i32>, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_pg-spawnd"));
    cmd.arg("steps");
    steps_using(cmd, plan)
}

fn steps_using(cmd: Command, plan: &str) -> (Option<i32>, String) {
    let out = command_output(cmd, plan);
    (out.status.code(), String::from_utf8(out.stdout).unwrap())
}

/// Run the CLI with a step payload and collect both diagnostic streams.
fn command_output(mut cmd: Command, plan: &str) -> std::process::Output {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(plan.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn the_plan_on_stdin_runs_and_the_receipt_surrounds_the_spawn_output() {
    let (code, out) =
        steps(r#"{"steps":[{"argv":["echo","{}"],"receipt":{"begin":"B","end":"E"}}]}"#);
    assert_eq!((code, out.as_str()), (Some(0), "B\n{}\n\nE\n"));
}

#[test]
fn the_exit_code_is_the_first_failing_steps_and_a_bad_plan_is_a_usage_error() {
    assert_eq!(steps(r#"{"steps":[{"argv":["false"]}]}"#).0, Some(1));
    assert_eq!(steps("{").0, Some(2));
}

#[test]
fn readiness_followup_steps_supply_guest_defaults_without_replacing_process_values() {
    let guest = tempfile::tempdir().unwrap();
    let home = guest.path();
    let config = home.join("config");
    std::fs::create_dir_all(config.join("plangraph")).unwrap();
    std::fs::write(
        config.join("plangraph/plangraph.env"),
        "PG_URL=https://file.example.invalid\nPG_TOKEN_FILE='~/keys/keeper.token'\n\
         PLANGRAPH_HOST_NAME=wsl-worker\nCLAUDE_CODE_SHELL=/bin/bash\nPG_TOKEN=fixture-inline-secret\nPATH=/unusable\n",
    )
    .unwrap();
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_pg-spawnd"), home.join("pg-spawnd")).unwrap();
    let mut cmd = Command::new("/usr/bin/env");
    cmd.env_clear()
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", config)
        .env("PATH", "/usr/bin:/bin")
        .env("PG_URL", "https://override.example.invalid")
        .args([
            format!("PATH={}:/usr/bin:/bin", home.display()),
            "pg-spawnd".into(),
            "steps".into(),
        ]);
    let (code, out) = steps_using(cmd, &serde_json::json!({"host_env_defaults": true, "steps": [{
        "argv": ["/bin/sh", "-c", "printf '%s\\n' \"$PG_URL\" \"$PG_TOKEN_FILE\" \"$PLANGRAPH_HOST_NAME\" \"$CLAUDE_CODE_SHELL\" \"${PG_TOKEN-unset}\"; command -v pg-spawnd"]
    }]}).to_string());
    assert_eq!(code, Some(0));
    assert_eq!(out, format!("https://override.example.invalid\n{0}/keys/keeper.token\nwsl-worker\n/bin/bash\nunset\n{0}/pg-spawnd\n", home.display()));
}

/// Malformed guest lines report their positions while valid defaults reach the step.
#[test]
fn round3_guest_defaults_skip_malformed_relative_and_nul_lines() {
    let guest = tempfile::tempdir().unwrap();
    let config = guest.path().join("guest.env");
    std::fs::write(
        &config,
        b"broken\nPG_TOKEN_FILE=relative\nCLAUDE_CODE_SHELL=/bin/sh\0bad\nPG_URL=https://fixture.invalid\nPLANGRAPH_HOST_NAME=fixture-guest\n",
    )
    .unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_pg-spawnd"))
        .arg("steps")
        .env_clear()
        .env("PLANGRAPH_ENV_FILE", config)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(
        br#"{"host_env_defaults":true,"steps":[{"argv":["/bin/sh","-c","printf '%s|%s|%s|%s' \"$PG_URL\" \"$PLANGRAPH_HOST_NAME\" \"$PG_TOKEN_FILE\" \"$CLAUDE_CODE_SHELL\""]}]}"#,
    ).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"https://fixture.invalid|fixture-guest||");
    let errors = String::from_utf8(output.stderr).unwrap();
    for line in [1, 2, 3] {
        assert!(
            errors.contains(&format!("guest plangraph.env line {line}:")),
            "{errors}"
        );
    }
    assert!(!errors.contains("relative") && !errors.contains("bad"));
}

fn git(dir: &std::path::Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=T", "-c", "user.email=t@example.invalid"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?}");
    String::from_utf8(out.stdout).unwrap().trim().into()
}

fn script(dir: &std::path::Path, name: &str, body: &str) -> String {
    pg_worker_core::executable_test_support::write_ready_script(
        dir,
        name,
        &format!("#!/bin/sh\n{body}\n"),
    )
    .display()
    .to_string()
}

fn check(repo: &std::path::Path, plangraph: &str, card: &str) -> (Option<i32>, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_pg-spawnd"));
    cmd.arg("check")
        .arg("--repo")
        .arg(repo)
        .arg("--python")
        .arg("python3")
        .arg("--plangraph")
        .arg(plangraph);
    steps_using(cmd, card)
}

#[test]
fn check_runs_the_preflight_then_the_card_commands_and_prints_the_result() {
    let repo = tempfile::tempdir().unwrap();
    git(repo.path(), &["init", "-q", "-b", "main"]);
    git(repo.path(), &["commit", "-q", "--allow-empty", "-m", "one"]);
    let head = git(repo.path(), &["rev-parse", "HEAD"]);
    let tools = tempfile::tempdir().unwrap();
    let plangraph = script(tools.path(), "plangraph", "exit 0");
    let card = format!(r#"{{"sha":"{head}","commands":[["echo","checked"]]}}"#);
    let (code, out) = check(repo.path(), &plangraph, &card);
    assert_eq!(code, Some(0), "{out}");
    assert!(out.contains("checked"), "{out}");
    let result = out.lines().rfind(|line| !line.is_empty()).unwrap();
    let result: serde_json::Value = serde_json::from_str(result).unwrap();
    assert_eq!(result["run_kind"], "check");
    assert_eq!(result["status"], "completed");
    assert_eq!(result["head_sha"], head);
    assert!(result["stamp"].is_string());
}

#[test]
fn check_refuses_before_commands_and_exits_20_when_the_preflight_fails() {
    let repo = tempfile::tempdir().unwrap();
    git(repo.path(), &["init", "-q", "-b", "main"]);
    git(repo.path(), &["commit", "-q", "--allow-empty", "-m", "one"]);
    let head = git(repo.path(), &["rev-parse", "HEAD"]);
    let tools = tempfile::tempdir().unwrap();
    let plangraph = script(
        tools.path(),
        "plangraph",
        "echo 'env check failed: toolchain: rustc is not pinned' >&2; exit 20",
    );
    let marker = repo.path().join("ran");
    let card = format!(
        r#"{{"sha":"{head}","commands":[["touch","{}"]]}}"#,
        marker.display()
    );
    let (code, out) = check(repo.path(), &plangraph, &card);
    assert_eq!(code, Some(20), "{out}");
    assert!(
        !marker.exists(),
        "no command may run after a refused preflight"
    );
    let result = out.lines().rfind(|line| !line.is_empty()).unwrap();
    let result: serde_json::Value = serde_json::from_str(result).unwrap();
    assert_eq!(result["status"], "refused");
    assert_eq!(result["preflight"], "failed:toolchain");
}

/// Exercise the spawner check entry point with its real Rust child and a fixture preflight.
#[test]
fn check_role_saves_native_results_and_uses_the_host_toolchain() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    let repo = root.join("repo");
    let tools = root.join("bin");
    let home = root.join("home");
    let cargo_bin = home.join(".cargo/bin");
    for dir in [&repo, &tools, &cargo_bin] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let target = root.join("shared-target");
    std::fs::create_dir(&target).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "one"]);
    let head = git(&repo, &["rev-parse", "HEAD"]);
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_pg-spawnd"), tools.join("pg-spawnd")).unwrap();
    for name in ["git", "touch"] {
        let program = std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|dir| dir.join(name))
            .find(|candidate| candidate.is_file())
            .unwrap();
        std::os::unix::fs::symlink(program, tools.join(name)).unwrap();
    }
    script(
        &tools,
        "plangraph",
        r#"case "$1 $2" in
  'rust-build env') printf 'PG_FIXTURE_BUILD_ENV=loaded\n' ;;
  'env check')
    if [ -f "$PG_FIXTURE_REFUSE" ]; then
      printf 'env check failed: venv: interpreter missing\n' >&2
      exit 20
    fi ;;
  *) exit 2 ;;
esac"#,
    );
    script(
        &cargo_bin,
        "cargo",
        r#"test "$CARGO_TARGET_DIR" = "$PLANGRAPH_CARGO_TARGET_DIR" || exit 1
test "$PG_FIXTURE_BUILD_ENV" = loaded || exit 1
printf 'fixture cargo checked\n'"#,
    );
    let output = test_python::command()
        .env("HOME", &home)
        .env("PATH", &tools)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_STATE_HOME", home.join(".state"))
        .env("PLANGRAPH_CARGO_TARGET_DIR", &target)
        .env_remove("PLANGRAPH_BUILD_MOUNTS")
        .env_remove("PLANGRAPH_ADMITTED_CARGO_TARGET")
        .env("PG_FIXTURE_REFUSE", root.join("refuse-preflight"))
        .args([
            "-c",
            r#"
import asyncio
import json
import os
from pathlib import Path
import sys
from unittest.mock import patch
from plangraph.spawner.runner import SpawnerRunner, spawn_service

root, head = Path(sys.argv[1]), sys.argv[2]
repo = root / 'repo'
service = spawn_service(SpawnerRunner(), state=root / 'runs-state')
with patch('plangraph.spawner.overflow.repo_interpreter', return_value=sys.executable):
    completed = asyncio.run(service._spawn(card={'sha': head, 'commands': [['cargo']]},
                                          role='check', cwd=str(repo), wait_seconds=None))
    Path(os.environ['PG_FIXTURE_REFUSE']).touch()
    refused = asyncio.run(service._spawn(
        card={'sha': head, 'commands': [['touch', str(root / 'command-ran')]]},
        role='check', cwd=str(repo), wait_seconds=None))
print(json.dumps({'completed': completed, 'refused': refused,
                  'saved': service.result(completed['run_id'])}))
"#,
        ])
        .arg(root)
        .arg(&head)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let completed = &result["completed"];
    assert_eq!(completed["status"], "completed", "{completed}");
    assert_eq!(completed["run_kind"], "check");
    assert_eq!(completed["role"], "check");
    assert_eq!(completed["head_sha"], head);
    assert_eq!(completed["base_admitted"], true);
    assert!(completed["chosen_leg"].is_null());
    assert_eq!(completed["check_preflight"], "ok");
    assert_eq!(completed["checks"][0]["label"], "command-1");
    assert_eq!(completed["checks"][0]["rc"], 0);
    assert_eq!(completed["exit_code"], 0);
    assert!(completed["stdout_tail"]
        .as_str()
        .unwrap()
        .contains("fixture cargo checked"));
    assert_eq!(result["saved"]["status"], "completed");
    assert_eq!(result["saved"]["check_stamp"], completed["check_stamp"]);
    let refused = &result["refused"];
    assert_eq!(refused["status"], "refused", "{refused}");
    assert_eq!(refused["exit_code"], 20);
    assert_eq!(refused["check_preflight"], "failed:venv");
    assert!(refused["error"].as_str().unwrap().contains("venv"));
    assert!(!root.join("command-ran").exists());
}

/// An older runner names the unsupported field and identifies its build.
#[test]
fn unknown_plan_field_reports_the_field_and_runner_version() {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_pg-spawnd"));
    cmd.arg("steps");
    let output = command_output(
        cmd,
        r#"{"future_guest_setting":true,"steps":[{"argv":["echo","must not run"]}]}"#,
    );
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(
        error.starts_with(&format!(
            "REFUSE steps pg-spawnd {}: ",
            env!("CARGO_PKG_VERSION")
        )),
        "{error}"
    );
    assert!(
        error.contains("unknown field `future_guest_setting`"),
        "{error}"
    );
}

/// Skip malformed guest settings, report their line numbers and keep their values private.
#[test]
fn malformed_guest_env_lines_do_not_discard_valid_defaults() {
    let home = tempfile::tempdir().unwrap();
    let env_file = home.path().join("plangraph.env");
    std::fs::write(
        &env_file,
        b"PG_URL=https://guest.example.invalid\nmissing-separator-sensitive\nPG_TOKEN_FILE=relative-sensitive\nmalformed-utf8=\xFF\nPLANGRAPH_HOST_NAME=fixture-guest\n",
    ).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_pg-spawnd"));
    cmd.arg("steps")
        .env_clear()
        .env("PLANGRAPH_ENV_FILE", env_file);
    let output = command_output(
        cmd,
        r#"{"host_env_defaults":true,"steps":[{"argv":["/bin/sh","-c","printf '%s\\n' \"$PG_URL\" \"$PLANGRAPH_HOST_NAME\" \"${PG_TOKEN_FILE-unset}\""]}]}"#,
    );
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        output.stdout,
        b"https://guest.example.invalid\nfixture-guest\nunset\n"
    );
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.contains("guest plangraph.env line 2:"), "{error}");
    assert!(error.contains("guest plangraph.env line 3:"), "{error}");
    assert!(
        error.contains("guest plangraph.env line 4: line is not valid UTF-8"),
        "{error}"
    );
    assert!(!error.contains("sensitive"));
}
