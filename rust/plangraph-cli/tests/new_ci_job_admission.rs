#![cfg(unix)]

//! Exercise exact workflow-job proof through the installed train push command.

#[path = "support/fast_check_paths.rs"]
mod runtime_paths;

use pg_worker_core::executable_test_support::write_ready_script;
use serde_json::{json, Value};
use std::{fs, path::Path, process::Command};

/// Populate the fixture without relying on the host's Git configuration.
fn git(repo: &Path, args: &[&str]) -> String {
    let mut command = Command::new("git");
    pg_worker_core::git_test_support::configure(&mut command, repo);
    let output = command.current_dir(repo).args(args).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap().trim().into()
}

/// The push verifier refuses a missing or skipped source job and emits exact IDs on success.
#[test]
fn check_chain_requires_a_green_job_on_the_introducing_branch() {
    let fixture = tempfile::tempdir().unwrap();
    let repo = fixture.path();
    let path = ".github/workflows/new.yml";
    let slug = "fixture/repo";
    let branch = "lane/example";
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["remote", "add", "origin", slug]);
    git(repo, &["commit", "--allow-empty", "-qm", "base"]);
    let base = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["update-ref", "refs/remotes/origin/main", &base]);
    git(repo, &["checkout", "-qb", branch]);
    fs::create_dir_all(repo.join(".github/workflows")).unwrap();
    fs::write(
        repo.join(path),
        "jobs:\n  new-job:\n    name: New job\n    runs-on: ubuntu-latest\n",
    )
    .unwrap();
    git(repo, &["add", path]);
    git(repo, &["commit", "-qm", "introduce job"]);
    let part = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "-q", "main"]);
    git(repo, &["merge", "--no-ff", "-qm", "train", &part]);
    let head = git(repo, &["rev-parse", "HEAD"]);
    let heads = "ordered-part-heads.txt";
    fs::write(repo.join(heads), &part).unwrap();
    let bin = repo.join("bin");
    fs::create_dir(&bin).unwrap();
    write_ready_script(
        &bin,
        "gh",
        r#"#!/bin/sh
case "$*" in
  *"pulls?state=open"*) cat pulls.json;;
  *"actions/workflows/new.yml/runs?"*) cat runs.json;;
  *"actions/runs/27/attempts/2/jobs?"*) cat jobs.json;;
  *) exit 8;;
esac
"#,
    );
    fs::write(
        repo.join("pulls.json"),
        json!([{"head":{"sha":part,"ref":branch,"repo":{"full_name":slug}}}]).to_string(),
    )
    .unwrap();
    fs::write(
        repo.join("runs.json"),
        json!({"workflow_runs":[{
            "id":27, "run_attempt":2, "status":"completed", "head_sha":part, "head_branch":branch,
            "repository":{"full_name":slug}, "head_repository":{"full_name":slug}, "path":path,
            "event":"pull_request", "display_title":"Tests: Example",
        }]})
        .to_string(),
    )
    .unwrap();
    let path_env = std::env::join_paths(
        std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let verify = |conclusion| {
        fs::write(
            repo.join("jobs.json"),
            json!({"total_count":1,"jobs":[{
                "id":54, "run_id":27, "run_attempt":2, "head_sha":part, "status":"completed",
                "name":"New job", "conclusion":conclusion,
            }]})
            .to_string(),
        )
        .unwrap();
        Command::new(runtime_paths::plangraph_binary())
            .current_dir(repo)
            .env("PATH", &path_env)
            .args([
                "land-train",
                "check-chain",
                "--repo",
                ".",
                "--head",
                &head,
                "--heads",
                heads,
                "--branch",
                "land/train-fixture",
            ])
            .output()
            .unwrap()
    };
    let skipped = verify("skipped");
    assert!(
        !skipped.status.success() && skipped.stdout.is_empty(),
        "{skipped:?}"
    );
    assert!(String::from_utf8_lossy(&skipped.stderr).contains("green_job_instances_missing"));
    let green = verify("success");
    assert!(green.status.success(), "{green:?}");
    let proof: Value = serde_json::from_slice(&green.stdout).unwrap();
    assert_eq!(
        proof,
        json!({
            "workflow":path, "job_key":"new-job", "head_sha":part, "head_branch":branch,
            "run_id":27, "run_attempt":2, "job_ids":[54], "conclusion":"success",
        })
    );
}
