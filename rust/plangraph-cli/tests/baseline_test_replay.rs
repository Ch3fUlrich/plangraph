//! Exercise baseline capture and replay through the CLI with a local Cargo stand-in.
#![cfg(unix)]

use pg_worker_core::{executable_test_support::write_executable, git_test_support};
use serde_json::{json, Value};
use std::{
    ffi::OsString,
    fs,
    path::Path,
    process::{Command, Output},
};

struct Fixture {
    temp: tempfile::TempDir,
    repo: std::path::PathBuf,
    path: OsString,
}

/// Invoke fixture Git without relying on machine identity.
fn git(root: &Path, args: &[&str]) {
    assert!(git_test_support::command(root)
        .args(args)
        .status()
        .unwrap()
        .success());
}

impl Fixture {
    /// Create two committed revisions with independently controlled suite results.
    fn new(base: &str, candidate: &str) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        let bin = temp.path().join("bin");
        fs::create_dir(&repo).unwrap();
        fs::create_dir(&bin).unwrap();
        git(&repo, &["init", "-q"]);
        for (result, subject) in [(base, "base"), (candidate, "candidate")] {
            fs::write(repo.join("outcome"), result).unwrap();
            fs::write(repo.join("revision"), subject).unwrap();
            git(&repo, &["add", "outcome", "revision"]);
            git(&repo, &["commit", "-qm", subject, "--allow-empty"]);
        }
        write_executable(
            bin.join("rustc"),
            "#!/bin/sh\nprintf 'rustc fixture\\nhost: fixture-target\\n'\n",
        );
        write_executable(
            bin.join("cargo"),
            r#"#!/bin/sh
if [ "$1" = "-Vv" ]; then
  if [ -f "${0%/*}/changed-version" ]; then
    printf 'cargo changed\n'
    exit 0
  fi
  printf 'cargo fixture\nhost: fixture-target\n'
  exit 0
fi
if [ "$1" = run ]; then
  [ "$*" = 'run --manifest-path rust/Cargo.toml -p pg-spawnd --bin ci-temporal -- cargo test -p fixture --lib' ] || exit 2
  shift 9
fi
if [ "$*" != 'test -p fixture --lib' ] || [ "$RUSTFLAGS" != '--cfg fixture' ] || [ -n "$BASELINE_UNRELATED_SECRET" ]; then
  exit 2
fi
[ -d "$CARGO_TARGET_DIR" ] || exit 2
printf 'fixture target: %s\n' "$CARGO_TARGET_DIR"
outcome=$(cat outcome)
if [ "$(cat revision)" = candidate ] && [ -f "${0%/*}/candidate-rerun" ]; then
  outcome=$(cat "${0%/*}/candidate-rerun")
fi
case "$outcome" in
    missing) echo 'error: no test target named fixture' >&2; exit 101 ;;
    compile) echo 'error: could not compile `fixture`' >&2; exit 101 ;;
    infrastructure) exit 15 ;;
esac
printf '     Running unittests src/lib.rs (target/debug/deps/fixture-a1b2)\n' >&2
case "$outcome" in
    zero) printf '\nrunning 0 tests\n\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\n' ;;
    pass) printf '\nrunning 1 test\ntest suite::full_context ... ok\n\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\n' ;;
    *) printf '\nrunning 1 test\ntest suite::%s ... FAILED\n\ntest result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out\n' "$outcome"; exit 101 ;;
esac
"#,
        );
        let path = std::env::join_paths(
            std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
        )
        .unwrap();
        Self { temp, repo, path }
    }

    /// Drive the command using a distinct unrelated environment setting and captured Rust flags.
    fn run(&self, args: &[&str], flags: &str) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_plangraph"));
        git_test_support::configure(&mut command, &self.repo);
        command
            .arg("baseline")
            .args(args)
            .env("PATH", &self.path)
            .env("RUSTC", "rustc")
            .env("RUSTFLAGS", flags)
            .env("BASELINE_UNRELATED_SECRET", "fixture")
            .env_remove("PLANGRAPH_ENV_FILE")
            .output()
            .unwrap()
    }

    /// Produce a candidate attempt and preserve the test process's exit status.
    fn capture(&self) -> std::path::PathBuf {
        let capture = self.temp.path().join("capture");
        let result = self.run(
            &[
                "capture-test",
                "--base",
                "HEAD^",
                "--out",
                capture.to_str().unwrap(),
                "--",
                "cargo",
                "test",
                "-p",
                "fixture",
                "--lib",
            ],
            "--cfg fixture",
        );
        assert_eq!(result.status.code(), Some(101), "{result:?}");
        capture.join("receipt.json")
    }

    /// Replay using a different ambient environment and return the persisted comparison.
    fn replay(&self, receipt: &Path) -> Value {
        let replay = self.temp.path().join("replay");
        let result = self.run(
            &[
                "replay-test",
                "--receipt",
                receipt.to_str().unwrap(),
                "--out",
                replay.to_str().unwrap(),
            ],
            "--cfg changed",
        );
        assert!(result.status.success(), "{result:?}");
        for name in [
            "base.stdout",
            "base.stderr",
            "candidate.stdout",
            "candidate.stderr",
        ] {
            assert!(replay.join(name).is_file(), "{name}");
        }
        serde_json::from_slice(&fs::read(replay.join("comparison.json")).unwrap()).unwrap()
    }
}

/// Capture the full selector and apply it with the recorded environment to both revisions.
#[test]
fn capture_and_replay_use_the_same_suite_and_context() {
    let f = Fixture::new("full_context", "full_context");
    let receipt = f.capture();
    let original = fs::read(&receipt).unwrap();
    let record: Value = serde_json::from_slice(&original).unwrap();
    assert_eq!(record["schema"], 1);
    assert_eq!(
        record["argv"],
        json!(["cargo", "test", "-p", "fixture", "--lib"])
    );
    assert_eq!(record["context"]["env"]["RUSTFLAGS"], "--cfg fixture");
    assert!(record["context"]["env"]
        .get("BASELINE_UNRELATED_SECRET")
        .is_none());
    assert_eq!(record["cwd"], ".");
    let result = f.replay(&receipt);
    assert_eq!(result["classification"], "inherited");
    assert!(result["reason"].is_null());
    assert_eq!(
        result["base"]["failed_test"],
        json!({"package":"fixture","binary":"fixture","test":"suite::full_context"})
    );
    assert_eq!(
        result["base"]["failed_test"],
        result["candidate"]["failed_test"]
    );
    assert_eq!(result["base"]["head_sha"], record["base_sha"]);
    assert_eq!(result["candidate"]["head_sha"], record["candidate_sha"]);
    assert_eq!(fs::read(receipt).unwrap(), original);
}

/// The Temporal runner prefix remains part of the captured and replayed selector.
#[test]
fn replay_preserves_the_temporal_wrapper() {
    let f = Fixture::new("full_context", "full_context");
    let capture = f.temp.path().join("capture");
    let result = f.run(
        &[
            "capture-test",
            "--base",
            "HEAD^",
            "--out",
            capture.to_str().unwrap(),
            "--",
            "cargo",
            "run",
            "--manifest-path",
            "rust/Cargo.toml",
            "-p",
            "pg-spawnd",
            "--bin",
            "ci-temporal",
            "--",
            "cargo",
            "test",
            "-p",
            "fixture",
            "--lib",
        ],
        "--cfg fixture",
    );
    assert_eq!(result.status.code(), Some(101), "{result:?}");
    let result = f.replay(&capture.join("receipt.json"));
    assert_eq!(result["classification"], "inherited");
    assert_eq!(result["context"]["execution_mode"], "ci-temporal");
}

/// A comparable test failure is different from a missing target, compiler or runner failure.
#[test]
fn replay_requires_completed_comparable_test_results() {
    for (base, classification, reason) in [
        ("pass", "candidate_only", None),
        ("different", "inconclusive", Some("base_failed_differently")),
        ("missing", "inconclusive", Some("missing_target")),
        ("compile", "inconclusive", Some("compile_failed")),
        (
            "infrastructure",
            "inconclusive",
            Some("infrastructure_failed"),
        ),
        ("zero", "inconclusive", Some("zero_tests")),
    ] {
        let f = Fixture::new(base, "full_context");
        let receipt = f.capture();
        let result = f.replay(&receipt);
        assert_eq!(result["classification"], classification, "{base}: {result}");
        assert_eq!(result["reason"], json!(reason), "{base}: {result}");
    }
    for (outcome, reason) in [
        ("pass", "candidate_did_not_repeat"),
        ("different", "candidate_did_not_repeat"),
        ("missing", "missing_target"),
        ("compile", "compile_failed"),
        ("infrastructure", "infrastructure_failed"),
        ("zero", "zero_tests"),
    ] {
        let f = Fixture::new("full_context", "full_context");
        let receipt = f.capture();
        fs::write(f.temp.path().join("bin/candidate-rerun"), outcome).unwrap();
        let result = f.replay(&receipt);
        assert_eq!(result["classification"], "inconclusive", "{result}");
        assert_eq!(result["reason"], reason, "{result}");
    }
    let f = Fixture::new("full_context", "full_context");
    let receipt = f.capture();
    fs::write(f.temp.path().join("bin/changed-version"), "").unwrap();
    let result = f.replay(&receipt);
    assert_eq!(result["classification"], "inconclusive", "{result}");
    assert_eq!(result["reason"], "context_mismatch", "{result}");
    assert_eq!(result["base"]["outcome"], "context_mismatch", "{result}");
}

/// An interrupted attempt cannot authorize either comparison execution.
#[test]
fn replay_refuses_an_incomplete_original_receipt() {
    let f = Fixture::new("full_context", "full_context");
    let receipt = f.capture();
    let mut record: Value = serde_json::from_slice(&fs::read(&receipt).unwrap()).unwrap();
    record["original"]["exit_code"] = Value::Null;
    fs::write(&receipt, serde_json::to_vec(&record).unwrap()).unwrap();
    let dest = f.temp.path().join("replay");
    let result = f.run(
        &[
            "replay-test",
            "--receipt",
            receipt.to_str().unwrap(),
            "--out",
            dest.to_str().unwrap(),
        ],
        "--cfg changed",
    );
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("incomplete test receipt"));
    assert!(!dest.exists());
}

/// Capture refuses unpinned inputs before executing the suite or publishing a receipt.
#[test]
fn capture_refuses_dirty_checkout_unresolved_base_and_unsupported_runner() {
    let f = Fixture::new("full_context", "full_context");
    let out = f.temp.path().join("capture");
    let try_capture = |base, executable, reason: &str| {
        let result = f.run(
            &[
                "capture-test",
                "--base",
                base,
                "--out",
                out.to_str().unwrap(),
                "--",
                executable,
                "test",
            ],
            "--cfg fixture",
        );
        assert!(!result.status.success(), "{result:?}");
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(stderr.contains(reason), "{stderr}");
        assert!(!out.join("receipt.json").exists());
    };
    try_capture("HEAD^", "rustc", "unsupported_runner");
    try_capture("unresolved", "cargo", "unresolved_base");
    fs::write(f.repo.join("untracked"), "fixture").unwrap();
    try_capture("HEAD^", "cargo", "dirty_checkout");
}
