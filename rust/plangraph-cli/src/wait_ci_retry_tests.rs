//! `wait ci` when `gh` fails: retry with backoff, the check rollup of the head, a named error.
use super::rollup::{self, Rollup};
use super::*;
use serde_json::json;
use std::cell::{Cell, RefCell};

fn run(id: u64, status: &str, conclusion: &str) -> Run {
    Run {
        id,
        status: status.into(),
        conclusion: conclusion.into(),
        head_sha: "h".into(),
        updated_at: String::new(),
    }
}

type Reads = Vec<Result<Vec<Run>, String>>;
type Rollups = Vec<Result<Rollup, String>>;

/// A clock that moves only when the wait sleeps; returns the outcome, the sleeps and the end time.
fn drive(reads: Reads, rollups: Rollups, deadline: u64, poll: u64) -> (Outcome, Vec<u64>, u64) {
    let elapsed = Cell::new(0u64);
    let sleeps = RefCell::new(Vec::new());
    let reads = RefCell::new(reads.into_iter());
    let rollups = RefCell::new(rollups.into_iter());
    let out = wait_ci_with_rollup(
        &mut |_| reads.borrow_mut().next().unwrap_or_else(|| Ok(vec![])),
        &mut |_| {
            rollups
                .borrow_mut()
                .next()
                .unwrap_or_else(|| Err("no rollup".into()))
        },
        &mut |d| {
            sleeps.borrow_mut().push(d.as_secs());
            elapsed.set(elapsed.get() + d.as_secs());
        },
        &mut || Duration::from_secs(elapsed.get()),
        Duration::from_secs(deadline),
        Duration::from_secs(poll),
        Some("h"),
    );
    let sleeps = sleeps.into_inner();
    (out, sleeps, elapsed.get())
}

#[test]
fn a_gh_that_fails_every_other_request_ends_within_one_poll_of_the_run_completing() {
    let failed = || Err("gh request failed".to_string());
    let (out, sleeps, end) = drive(
        vec![
            failed(),
            Ok(vec![run(7, "in_progress", "")]),
            failed(),
            Ok(vec![run(7, "in_progress", "")]),
            failed(),
            Ok(vec![run(7, "completed", "success")]),
        ],
        vec![],
        5400,
        20,
    );
    assert_eq!(
        out,
        Outcome::Green {
            detail: "run=7 conclusion=success".into()
        }
    );
    // A failed read is retried after a short pause, never after a full poll.
    assert_eq!(sleeps, vec![2, 20, 2, 20, 2], "{sleeps:?}");
    assert!(end < 120, "ended at {end}s");
}

#[test]
fn persistent_gh_failure_is_a_named_error_long_before_the_deadline() {
    let reads = (0..1000)
        .map(|_| Err("gh request failed: Unknown JSON field: \"attempt\"".to_string()))
        .collect();
    let (out, sleeps, end) = drive(reads, vec![], 5400, 20);
    let Outcome::Error { detail } = &out else {
        panic!("{out:?}")
    };
    assert!(
        detail.contains(&format!("{MAX_FAILED_READS} reads in a row"))
            && detail.contains("Unknown JSON field"),
        "{detail}"
    );
    assert_eq!(out.code(), 2);
    assert_eq!(out.word(), "error");
    // The pauses back off: 2, 4, 8, 16 s, capped by the poll.
    assert_eq!(sleeps, vec![2, 4, 8, 16], "{sleeps:?}");
    assert!(end < 120, "ended at {end}s");
}

#[test]
fn when_runs_cannot_be_listed_the_rest_source_decides_once_the_run_completes() {
    let reads = (0..10)
        .map(|_| Err("gh request failed".to_string()))
        .collect();
    let (out, _, end) = drive(
        reads,
        vec![
            Ok(Rollup::Pending("1 of 3 checks pending: ci-gate".into())),
            Ok(Rollup::Pending("1 of 3 checks pending: ci-gate".into())),
            Ok(Rollup::Done(Outcome::Red {
                detail: "rollup: checks failed: rust-test".into(),
            })),
        ],
        5400,
        20,
    );
    assert_eq!(
        out,
        Outcome::Red {
            detail: "rollup: checks failed: rust-test".into()
        }
    );
    assert!(end < 60, "ended at {end}s");
}

#[test]
fn a_readable_rest_source_that_is_still_pending_is_not_a_failure() {
    // Runs never readable, the rollup readable and pending: the wait runs to its deadline.
    let reads = (0..1000)
        .map(|_| Err("gh request failed".to_string()))
        .collect();
    let rollups = (0..1000)
        .map(|_| {
            Ok(Rollup::Pending(
                "2 of 9 checks pending: rust, ci-gate".into(),
            ))
        })
        .collect();
    let (out, _, end) = drive(reads, rollups, 300, 20);
    let Outcome::Timeout { detail } = &out else {
        panic!("{out:?}")
    };
    assert!(detail.contains("rollup: 2 of 9 checks pending"), "{detail}");
    assert_eq!(end, 300);
}

/// A REST run of `abc` in the tests workflow.
fn rest_run(
    id: u64,
    status: &str,
    conclusion: Option<&str>,
    title: &str,
    attempt: u64,
) -> serde_json::Value {
    json!({"id": id, "status": status, "conclusion": conclusion, "head_sha": "abc", "event": "pull_request",
           "name": "tests", "display_title": title, "run_attempt": attempt, "check_suite_id": id * 10,
           "updated_at": "2026-12-05T10:00:00Z"})
}

/// The jobs of a draft lane run: a literal green ci-gate whose only step is the no-test witness.
fn draft_jobs() -> serde_json::Value {
    json!({"total_count": 2, "jobs": [
        {"name": "ci-gate", "status": "completed", "conclusion": "success", "steps": [
            {"name": "Set up job", "status": "completed", "conclusion": "success"},
            {"name": "Draft lane without test proof", "status": "completed", "conclusion": "success"},
            {"name": "Complete job", "status": "completed", "conclusion": "success"}
        ]},
        {"name": "Select suites for this change", "status": "completed", "conclusion": "skipped"}
    ]})
}

/// `rest_verdict` against canned endpoints; returns the verdict and the endpoints it asked for.
fn rest(answers: Vec<(&str, serde_json::Value)>) -> (Result<Rollup, String>, Vec<String>) {
    let asked = RefCell::new(Vec::new());
    let verdict = rollup::rest_verdict("tests.yml", "abc", |endpoint| {
        asked.borrow_mut().push(endpoint.to_owned());
        answers
            .iter()
            .find(|(e, _)| *e == endpoint)
            .map(|(_, v)| v.clone())
            .ok_or_else(|| format!("not served: {endpoint}"))
    });
    (verdict, asked.into_inner())
}

const RUNS: &str = "actions/workflows/tests.yml/runs?head_sha=abc&per_page=30";

#[test]
fn the_fallback_never_takes_a_green_draft_lane_gate_for_the_test_run() {
    let runs = json!({"workflow_runs": [
        rest_run(103, "completed", Some("success"), "Draft lane check 103", 2),
        rest_run(102, "in_progress", None, "batch t", 1)
    ]});
    let (verdict, asked) = rest(vec![
        (RUNS, runs),
        (
            "actions/runs/103/attempts/2/jobs?per_page=100",
            draft_jobs(),
        ),
    ]);
    assert_eq!(
        verdict.unwrap(),
        Rollup::Pending("run=102 status=in_progress".into())
    );
    assert_eq!(asked.len(), 2, "{asked:?}");
    // An unconfirmed draft marker is an error, never a green.
    let runs = json!({"workflow_runs": [rest_run(103, "completed", Some("success"), "Draft lane check 103", 2)]});
    let mut counterfeit = draft_jobs();
    counterfeit["jobs"][0]["steps"][1]["name"] = json!("Gate");
    let (verdict, _) = rest(vec![
        (RUNS, runs),
        ("actions/runs/103/attempts/2/jobs?per_page=100", counterfeit),
    ]);
    assert!(verdict.is_err(), "{verdict:?}");
}

#[test]
fn the_newest_test_run_decides_and_its_own_check_suite_names_the_failed_checks() {
    let red = json!({"workflow_runs": [
        rest_run(101, "completed", Some("success"), "batch t", 1),
        rest_run(102, "completed", Some("failure"), "batch t", 3)
    ]});
    let suite = json!({"total_count": 3, "check_runs": [
        {"name": "rust-test", "status": "completed", "conclusion": "failure"},
        {"name": "browser", "status": "completed", "conclusion": "skipped"},
        {"name": "ci-gate", "status": "completed", "conclusion": "failure"}
    ]});
    let (verdict, asked) = rest(vec![
        (RUNS, red.clone()),
        ("check-suites/1020/check-runs?per_page=100", suite),
    ]);
    assert_eq!(
        verdict.unwrap(),
        Rollup::Done(Outcome::Red {
            detail: "run=102 conclusion=failure; checks failed: rust-test, ci-gate".into()
        })
    );
    assert_eq!(asked[1], "check-suites/1020/check-runs?per_page=100");
    let truncated = json!({"total_count": 150, "check_runs": []});
    let (verdict, _) = rest(vec![
        (RUNS, red),
        ("check-suites/1020/check-runs?per_page=100", truncated),
    ]);
    assert!(verdict.is_err(), "a partial check list never decides");
    let green =
        json!({"workflow_runs": [rest_run(102, "completed", Some("success"), "batch t", 1)]});
    assert_eq!(
        rest(vec![(RUNS, green)]).0.unwrap(),
        Rollup::Done(Outcome::Green {
            detail: "run=102 conclusion=success".into()
        })
    );
    let none = json!({"workflow_runs": []});
    assert_eq!(
        rest(vec![(RUNS, none)]).0.unwrap(),
        Rollup::Pending("no run seen for this head".into())
    );
    assert!(rest(vec![(RUNS, json!({"message": "Not Found"}))])
        .0
        .is_err());
}

#[test]
fn the_run_list_asks_only_for_fields_every_gh_serves() {
    // gh 2.45 has no `attempt` field for `run list`: asking for it failed every request (12-04).
    let options = Options {
        workflow: "tests.yml".into(),
        ..Options::default()
    };
    let args = run_list_args(&options, "batch/x");
    let fields = args.last().unwrap();
    let served = [
        "conclusion",
        "createdAt",
        "databaseId",
        "displayTitle",
        "event",
        "headBranch",
        "headSha",
        "name",
        "number",
        "startedAt",
        "status",
        "updatedAt",
        "url",
        "workflowDatabaseId",
        "workflowName",
    ];
    for field in fields.split(',') {
        assert!(served.contains(&field), "{field} in {fields}");
    }
}

#[test]
fn a_marker_run_listed_without_its_attempt_reads_the_attempt_from_the_run() {
    let rows = json!([
        {"databaseId": 102, "headSha": "abc", "status": "completed", "conclusion": "success",
         "displayTitle": "PR metadata check 102", "event": "pull_request", "workflowName": "tests"},
        {"databaseId": 101, "headSha": "abc", "status": "in_progress", "conclusion": ""}
    ]);
    let asked = RefCell::new(Vec::new());
    let latest = newest_workflow_run(&rows.to_string(), "abc", |endpoint| {
        asked.borrow_mut().push(endpoint.to_owned());
        if endpoint == "actions/runs/102" {
            return Ok(json!({"id": 102, "run_attempt": 2}));
        }
        assert_eq!(endpoint, "actions/runs/102/attempts/2/jobs?per_page=100");
        Ok(json!({"total_count": 2, "jobs": [
            {"name": "ci-pr-description", "conclusion": "success"},
            {"name": "Select suites for this change", "conclusion": "skipped"}
        ]}))
    })
    .unwrap()
    .unwrap();
    assert_eq!((latest.id, latest.status.as_str()), (101, "in_progress"));
    assert_eq!(asked.borrow().len(), 2, "{asked:?}");
}

#[test]
fn a_failed_gh_names_its_first_error_line() {
    let mut failing = Command::new("sh");
    failing.args([
        "-c",
        "echo 'Unknown JSON field: \"attempt\"' >&2; echo 'Available fields:' >&2; exit 1",
    ]);
    let (status, _, stderr) = run_limited(&mut failing, Duration::from_secs(20)).unwrap();
    assert!(!status.success());
    assert_eq!(
        gh_failure(&stderr),
        "gh request failed: Unknown JSON field: \"attempt\""
    );
    assert_eq!(gh_failure("\n\n"), "gh request failed");
}
