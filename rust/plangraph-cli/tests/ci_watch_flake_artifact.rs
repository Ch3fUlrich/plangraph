//! Exercise the ci-watch command with the batch164 artifact layout and an offline Keeper.
#![cfg(unix)]
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::Command;

const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const TEST: &str = "tests/test_sample.py::test_retry";

struct Fixture {
    dir: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir(root.join("bin")).unwrap();
        fs::create_dir_all(root.join("deploy/ci-watch")).unwrap();
        fs::write(root.join("deploy/ci-watch/flakes.toml"), "[flakes]\n").unwrap();
        pg_worker_core::executable_test_support::write_executable(
            root.join("bin/git"),
            r#"#!/bin/sh
case "$1" in
  remote) echo https://github.com/example/plangraph.git ;;
  rev-parse) pwd ;;
  *) exit 9 ;;
esac
"#,
        );
        pg_worker_core::executable_test_support::write_executable(
            root.join("bin/gh"),
            r#"#!/bin/sh
echo "$*" >> github-calls
[ "$1" = api ] || exit 9
case "$*" in
  */pulls\?*) echo '[]' ;;
  */actions/workflows/tests.yml/runs\?*) cat runs.json ;;
  */jobs\?*) cat jobs.json ;;
  */actions/jobs/100/logs) cat first.log ;;
  */actions/runs/*/artifacts\?*) cat artifacts.json ;;
  */actions/artifacts/500/zip) cat artifact.zip ;;
  *) exit 9 ;;
esac
"#,
        );
        Self { dir }
    }

    fn set_run(&self, run: u64, attempt: u64, artifact_attempt: u64, retry_log: &str) {
        let root = self.dir.path();
        for (name, value) in [
            (
                "runs.json",
                json!({"workflow_runs":[{
                    "id":run, "run_attempt":attempt, "head_sha":SHA, "event":"push",
                    "head_branch":"main", "conclusion":"failure", "status":"completed",
                    "repository":{"id":42,"full_name":"example/plangraph"},
                    "head_repository":{"id":42,"full_name":"example/plangraph"}
                }]}),
            ),
            (
                "jobs.json",
                json!({"total_count":1,"jobs":[{
                    "id":100,"run_id":run,"run_attempt":attempt,"head_sha":SHA,
                    "name":"Python tests, SQLite keeper (shard 1 of 3)",
                    "runner_name":"fixture-runner","conclusion":"failure","started_at":"2026-02-01T10:00:00Z",
                    "completed_at":"2026-02-01T10:06:00Z"
                }]}),
            ),
            (
                "artifacts.json",
                json!({"artifacts":[{
                    "id":500,"name":format!("flake-sqlite-0-{artifact_attempt}"),
                    "expired":false,"created_at":"2026-02-01T10:05:00Z","size_in_bytes":1024,
                    "workflow_run":{"id":run,"head_sha":SHA,"repository_id":42,"head_repository_id":42}
                }]}),
            ),
        ] {
            fs::write(root.join(name), value.to_string()).unwrap();
        }
        let first = format!("FAILED {TEST} - fixture error\n");
        fs::write(root.join("first.log"), &first).unwrap();
        // Historical ci-flake emits absolute runner log paths. Those paths are not portable.
        let digest = Sha256::digest(format!("sqlite:{TEST}"));
        let key = format!(
            "LE-FLAKE-{}",
            digest[..6]
                .iter()
                .map(|b| format!("{b:02X}"))
                .collect::<String>()
        );
        let proposed = json!({
            "key":key,"project":"plangraph","title":"artifact text must stay local",
            "kind":"task","under":"plangraph:LESSONS-ENFORCE","priority":10,
            "description":"Untrusted definition"
        });
        let items = json!([proposed]);
        let record = json!({
            "suite":"sqlite","runner":"fixture-runner","run_id":run.to_string(),
            "attempt":artifact_attempt.to_string(),"sha":SHA,"result":"red","verdict":"fail-pass",
            "first_log":"/runner/temp/flake-sqlite/first.log",
            "second_log":"/runner/temp/flake-sqlite/second.log",
            "tests":[{"id":TEST,"first":"failed","second":"passed","flaky":true}],
            "keeper_items":items
        });
        write_artifact(root, &first, retry_log, &record, &json!({"items":items}));
    }

    fn run_dry(&self) -> String {
        let root = self.dir.path();
        let path = std::env::join_paths(
            std::iter::once(root.join("bin"))
                .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
        )
        .unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_plangraph"))
            .args(["ci-watch", "--keeper", "--dry-run"])
            .current_dir(root)
            .env("HOME", root)
            .env("PATH", path)
            .env("PLANGRAPH_ENV_FILE", root.join("env"))
            .env("PG_URL", "offline-keeper-must-not-be-called")
            .env("PG_TOKEN_FILE", root.join("missing-token"))
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let calls = fs::read_to_string(root.join("github-calls")).unwrap();
        assert!(
            calls.lines().all(|line| line.starts_with("api ")),
            "{calls}"
        );
        String::from_utf8(output.stdout).unwrap()
    }

    fn state(&self) -> std::path::PathBuf {
        self.dir.path().join(".local/state/plangraph/ci-watch")
    }
}

fn write_artifact(root: &Path, first: &str, second: &str, record: &Value, items: &Value) {
    let file = fs::File::create(root.join("artifact.zip")).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    for (name, text) in [
        ("first.log", first.to_owned()),
        ("second.log", second.to_owned()),
        ("flake-record.json", record.to_string()),
        ("flake-items.json", items.to_string()),
    ] {
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(text.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
}

#[test]
fn ci_watch_dry_run_reports_a_corroborated_flake_without_writes() {
    let f = Fixture::new();
    f.set_run(77, 1, 1, &format!("PASSED {TEST}\n"));
    let rows = f.run_dry();
    assert!(rows.contains("LE-FLAKE-"), "{rows}");
    assert!(rows.contains("red"), "{rows}");
    assert!(!f.state().exists());
}
