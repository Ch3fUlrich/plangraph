//! `plangraph wait ci` while `gh` fails: it ends with CI, or with a named error, never at the deadline.
#![cfg(unix)]
mod wait_support;
use std::fs;
use std::time::{Duration, Instant};
use wait_support::{fake_gh, wait, wait_command};

const IN_PROGRESS: &str =
    r#"[{"databaseId":7,"status":"in_progress","conclusion":"","headSha":"abc"}]"#;
const GREEN: &str =
    r#"[{"databaseId":7,"status":"completed","conclusion":"success","headSha":"abc"}]"#;

#[test]
fn a_gh_that_fails_every_other_request_ends_within_one_poll_of_the_last_check() {
    let dir = tempfile::tempdir().unwrap();
    let bin = fake_gh(dir.path(), IN_PROGRESS);
    fs::write(dir.path().join("run-list-mode"), "alternate").unwrap();
    let mut child = wait_command(
        dir.path(),
        &bin,
        &["ci", "--pr", "1270", "--deadline", "5400", "--poll", "2"],
    )
    .stdout(std::process::Stdio::piped())
    .spawn()
    .unwrap();
    std::thread::sleep(Duration::from_secs(4));
    assert!(child.try_wait().unwrap().is_none(), "ended before CI did");
    fs::write(dir.path().join("runs.json"), GREEN).unwrap();
    let completed = Instant::now();
    let out = child.wait_with_output().unwrap();
    assert!(
        completed.elapsed() < Duration::from_secs(8),
        "{:?} after the run completed",
        completed.elapsed()
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        text.contains("WAIT ci green run=7 conclusion=success"),
        "{text}"
    );
    let calls = fs::read_to_string(dir.path().join("run-list-count")).unwrap();
    assert!(calls.trim().parse::<u32>().unwrap() >= 3, "{calls}");
}

#[test]
fn persistent_gh_failure_exits_with_a_named_error_before_the_deadline() {
    let dir = tempfile::tempdir().unwrap();
    let bin = fake_gh(dir.path(), GREEN);
    fs::write(dir.path().join("run-list-mode"), "always").unwrap();
    let started = Instant::now();
    let out = wait(
        dir.path(),
        &bin,
        &["ci", "--pr", "9", "--deadline", "600", "--poll", "1"],
    );
    assert!(
        started.elapsed() < Duration::from_secs(60),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        text.contains("WAIT ci error") && text.contains("HTTP 502: Bad Gateway"),
        "{text}"
    );
    let record = fs::read_to_string(dir.path().join("job/waits/ci-pr9.json")).unwrap();
    assert!(record.contains("\"outcome\": \"error\""), "{record}");
}

#[test]
fn the_check_rollup_of_the_head_decides_while_its_runs_cannot_be_read() {
    let dir = tempfile::tempdir().unwrap();
    let bin = fake_gh(dir.path(), IN_PROGRESS);
    fs::write(dir.path().join("run-list-mode"), "always").unwrap();
    fs::write(
        dir.path().join("checks.json"),
        r#"{"total_count":3,"check_runs":[
            {"name":"rust-test","status":"completed","conclusion":"failure"},
            {"name":"browser","status":"completed","conclusion":"skipped"},
            {"name":"ci-gate","status":"completed","conclusion":"failure"}]}"#,
    )
    .unwrap();
    let out = wait(
        dir.path(),
        &bin,
        &["ci", "--pr", "9", "--deadline", "600", "--poll", "1"],
    );
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        text.contains("WAIT ci red rollup: checks failed: rust-test, ci-gate"),
        "{text}"
    );
    let log = fs::read_to_string(dir.path().join("gh.log")).unwrap();
    assert!(log.contains("commits/abc/check-runs"), "{log}");
}
