#![cfg(unix)]

use serde_json::json;
use std::{fs, path::Path, process::Command};

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(repo)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
    String::from_utf8_lossy(&output.stdout).trim().into()
}

#[test]
fn settlement_deploy_runs_step_three_for_the_landed_tip() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-qb", "main"]);
    fs::create_dir(repo.join("deploy")).unwrap();
    fs::write(repo.join("deploy/manifest.toml"), "").unwrap();
    git(repo, &["add", "deploy"]);
    git(repo, &["commit", "-qm", "base"]);
    let base = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["switch", "-qc", "train"]);
    git(repo, &["commit", "--allow-empty", "-qm", "train"]);
    let train = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["switch", "-q", "main"]);
    git(repo, &["merge", "--no-ff", "--no-edit", "train"]);
    let landed = git(repo, &["rev-parse", "HEAD"]);

    let journal = repo.join("sequence.json");
    let entries = ["hold-timers", "backups"].map(|step| {
        json!({
            "revision": train, "step": step, "direction": "forward",
            "state": "done", "at": 1, "reason": null
        })
    });
    fs::write(
        &journal,
        json!({"version": 1, "entries": entries}).to_string(),
    )
    .unwrap();
    let handoff = repo.join("handoff.json");
    fs::write(
        &handoff,
        json!({
            "journal": journal, "hosts": ["controller.invalid", "builder.invalid", "worker.invalid"]
        })
        .to_string(),
    )
    .unwrap();
    let plan = repo.join("plan.json");
    fs::write(&plan, r#"{"targets":[],"blockers":[]}"#).unwrap();

    let deploy = || {
        Command::new(env!("CARGO_BIN_EXE_plangraph"))
            .current_dir(repo)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", repo)
            .env("PG_LAND_ROLLOUT_HANDOFF", &handoff)
            .args([
                "land-train",
                "deploy-train",
                "--repo",
                ".",
                "--base",
                &base,
                "--train-head",
                &train,
                "--merge",
                &landed,
                "--plan",
            ])
            .arg(&plan)
            .arg("--state-dir")
            .arg(repo.join("state"))
            .output()
            .unwrap()
    };

    git(repo, &["update-ref", "refs/remotes/origin/main", &base]);
    let behind = deploy();
    assert!(
        String::from_utf8_lossy(&behind.stdout).contains("origin/main differs"),
        "{behind:?}"
    );
    git(repo, &["update-ref", "refs/remotes/origin/main", &landed]);
    let ready = deploy();
    let out = String::from_utf8_lossy(&ready.stdout);
    assert!(ready.status.success(), "{ready:?}");
    assert!(
        out.contains(&format!("rollout verify-merge {landed}")),
        "{ready:?}"
    );
    assert!(out.contains("deploy: none"), "{ready:?}");
}
