#![cfg(unix)]

use pg_worker_core::executable_test_support::write_executable;
use serde_json::json;
use std::{fs, path::Path, process::Command};

fn git(repo: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(repo)
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

/// Perform a keeper/spawner drop-in deployment against an isolated user manager and Keeper client.
fn deploy(failure: bool) {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let before = root.join("before");
    let after = root.join("after");
    let origin = root.join("origin");
    let tools = root.join("tools");
    for dir in [&before, &after, &origin, &tools] {
        fs::create_dir(dir).unwrap();
    }
    for repo in [&before, &after, &origin] {
        git(repo, &["init", "-qb", "main"]);
        fs::write(repo.join("decisions.md"), "| D-1 | fixture |\n").unwrap();
        git(repo, &["add", "decisions.md"]);
        git(repo, &["commit", "-qm", "seed"]);
    }
    git(
        &after,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    let drop_in = root.join("live.conf");
    let candidate = root.join("candidate.conf");
    fs::write(&drop_in, before.to_str().unwrap()).unwrap();
    fs::write(&candidate, after.to_str().unwrap()).unwrap();
    write_executable(
        tools.join("systemctl"),
        r#"#!/bin/sh
set -eu
case "$2" in
  show) if [ "$4" = InvocationID ]; then printf 'fixture-invocation\n'; else cat "$HOME/live.conf"; fi;;
  daemon-reload|restart) printf '%s %s\n' "$2" "${3:-}" >> "$HOME/trace";;
  *) exit 99;;
esac
"#,
    );
    write_executable(
        tools.join("probe"),
        r#"#!/bin/sh
set -eu
[ "$1" = keeper ] && [ "$2" = --as ]
printf '%s\n' "$4" >> "$HOME/trace"
case "$4" in
  claim) [ ! -e "$HOME/refuse-claim" ];;
  release) ;;
  close-merged) [ "$7" = --from-open ] && [ "$#" = 7 ];;
  *) exit 99;;
esac
"#,
    );
    if failure {
        fs::write(root.join("refuse-claim"), "").unwrap();
    }
    let config = root.join("deploy.json");
    fs::write(
        &config,
        json!({
            "previous_checkout": before, "checkout": after,
            "drop_in": drop_in, "candidate_drop_in": candidate,
            "spawner_service": "fixture-spawner.service",
            "client": tools.join("probe"), "claim_role": "build", "probe_item": "fixture:PROBE",
            "close_role": "router", "close_item": "fixture:CLOSE", "decision": "D-1",
            "decisions_path": "decisions.md"
        })
        .to_string(),
    )
    .unwrap();

    let mut command = Command::new(env!("CARGO_BIN_EXE_plangraph"));
    command.env_clear().env("HOME", root).env(
        "PATH",
        std::env::join_paths([tools.as_path(), Path::new("/usr/bin")]).unwrap(),
    );
    if failure {
        command.args(["keeper-restart", "--deploy"]).arg(config);
    } else {
        let head = Command::new("git")
            .current_dir(&after)
            .args(["rev-parse", "HEAD"])
            .output()
            .unwrap();
        let head = String::from_utf8_lossy(&head.stdout);
        command
            .env("PG_KEEPER_DEPLOY_CONFIG", &config)
            .args([
                "land-train",
                "deploy-host",
                "--op",
                "install",
                "--unit",
                "plangraph-keeper.service",
                "--repo",
            ])
            .arg(&after)
            .args(["--rev", head.trim()]);
    }
    let result = command.output().unwrap();
    let trace = fs::read_to_string(root.join("trace")).unwrap_or_default();
    if failure {
        assert_eq!(result.status.code(), Some(1), "{result:?}");
        assert!(String::from_utf8_lossy(&result.stderr).contains("claim probe"));
        assert_eq!(
            fs::read_to_string(drop_in).unwrap(),
            before.to_str().unwrap()
        );
        assert_eq!(trace.matches("restart plangraph-keeper.service").count(), 2);
        assert_eq!(trace.matches("restart fixture-spawner.service").count(), 2);
        assert!(!trace.contains("close-merged"));
    } else {
        assert!(result.status.success(), "{result:?}");
        assert!(String::from_utf8_lossy(&result.stdout).contains("fixture-invocation"));
        assert_eq!(
            fs::read_to_string(drop_in).unwrap(),
            after.to_str().unwrap()
        );
        assert_eq!(
            trace.lines().collect::<Vec<_>>(),
            [
                "daemon-reload ",
                "restart plangraph-keeper.service",
                "restart fixture-spawner.service",
                "claim",
                "release",
                "close-merged"
            ]
        );
    }
}

#[test]
fn successful_smoke_after_both_restarts_keeps_the_candidate_drop_in() {
    deploy(false);
}

#[test]
fn keeper_that_refuses_claims_restores_the_previous_drop_in_and_restarts_it() {
    deploy(true);
}
