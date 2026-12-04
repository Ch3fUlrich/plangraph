use serde_json::{json, Value};
use std::process::{Command, Output};

const DAY: i64 = 86_400_000;
const TRIAL: i64 = 3 * DAY;
const END: &str = "1970-01-07";
const REPO: &str = "fixture/project";
const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const OTHER_HEAD: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn attempt(run: u64, number: u32, pr: u64, start: i64, end: i64, result: &str) -> Value {
    json!({
        "repository": REPO, "run_id": run, "attempt": number, "head": HEAD,
        "started_at_ms": start, "ended_at_ms": end, "conclusion": result,
        "event": "pull_request", "base_ref": "main", "head_ref": "land/train-fixture",
        "labels": ["land-part"], "full_selected": true, "event_pr": pr, "full_train_pr": pr,
        "registered_train": {"repository": REPO, "train_pr": pr, "head": HEAD}
    })
}

fn landing(pr: u64, merge: char, end: i64, included: Value) -> Value {
    json!({"train_pr": pr, "head": HEAD, "merge_sha": merge.to_string().repeat(40),
           "landed_at_ms": end, "included_parts": included})
}

fn facts(ci_attempts: Vec<Value>, landings: Vec<Value>) -> Value {
    json!({"repository": REPO, "coverage_start_ms": 0, "coverage_end_ms": 6 * DAY,
           "ci_attempts": ci_attempts, "landings": landings})
}

fn comparison_fixture() -> Value {
    let cross = attempt(10, 1, 101, TRIAL - 30, TRIAL + 10, "failure");
    let landed = landing(
        101,
        'c',
        TRIAL,
        json!([
            {"batch_pr": 2, "item_keys": ["fixture:b", "fixture:c"]},
            {"batch_pr": 3, "item_keys": ["fixture:c", "fixture:d"]}
        ]),
    );
    facts(
        vec![
            attempt(1, 1, 90, -10, 0, "success"),
            attempt(2, 1, 91, DAY, DAY + 100, "failure"),
            attempt(3, 1, 92, DAY + 20, DAY + 80, "success"),
            cross.clone(),
            attempt(11, 1, 102, TRIAL - 20, TRIAL + 20, "timed_out"),
            attempt(10, 2, 101, TRIAL + 2, TRIAL + 15, "action_required"),
            attempt(12, 1, 103, TRIAL + DAY, TRIAL + DAY + 10, "cancelled"),
            attempt(13, 1, 104, 6 * DAY - 1, 6 * DAY, "failure"),
            cross,
        ],
        vec![
            landing(
                90,
                'd',
                0,
                json!([{"batch_pr": 1, "item_keys": ["fixture:a"]}]),
            ),
            landed.clone(),
            landing(
                103,
                'e',
                6 * DAY,
                json!([{"batch_pr": 4, "item_keys": ["fixture:e"]}]),
            ),
            landed,
        ],
    )
}

fn cli(home: &std::path::Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_plangraph"))
        .env("HOME", home)
        .args(["land-timeline", "report"])
        .args(args)
        .output()
        .unwrap()
}

fn fixture_run(facts: &Value, args: &[&str]) -> Output {
    let dir = tempfile::tempdir().unwrap();
    let ledger = dir
        .path()
        .join(".local/state/plangraph/land-timeline.jsonl");
    std::fs::create_dir_all(ledger.parent().unwrap()).unwrap();
    // The experiment has its own facts and must succeed even if a stage row cannot be loaded.
    let original = b"stage ledger sentinel\n";
    std::fs::write(&ledger, original).unwrap();
    let capture = dir.path().join("capture.json");
    let bytes = serde_json::to_vec(facts).unwrap();
    std::fs::write(&capture, &bytes).unwrap();
    let args: Vec<_> = args
        .iter()
        .map(|arg| {
            if *arg == "@facts" {
                capture.to_str().unwrap()
            } else {
                arg
            }
        })
        .collect();
    let out = cli(dir.path(), &args);
    assert_eq!(std::fs::read(capture).unwrap(), bytes);
    assert_eq!(std::fs::read(ledger).unwrap(), original);
    out
}

const FLAGS: &[&str] = &["--experiment-end", END, "--facts", "@facts"];

fn report(facts: &Value) -> String {
    let out = fixture_run(facts, FLAGS);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn refuses(facts: &Value, args: &[&str], diagnostic: &str) {
    let out = fixture_run(facts, args);
    assert!(!out.status.success(), "expected refusal for {diagnostic}");
    assert!(
        out.stdout.is_empty(),
        "metrics before refusing {diagnostic}"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains(diagnostic),
        "missing {diagnostic}: {stderr}"
    );
}

#[test]
fn experiment_report_counts_batches_items_attempts_and_red_trains_in_adjacent_windows() {
    let output = report(&comparison_fixture());
    for line in [
        "baseline: 1 batches (0.014/h), 1 items (0.014/h), 3 test attempts, 3.00 attempts per landed batch",
        "trial: 2 batches (0.028/h), 3 items (0.042/h), 4 test attempts, 2.00 attempts per landed batch",
        "1970-01-01: 0 red trains",
        "1970-01-02: 1 red trains",
        "1970-01-04: 2 red trains",
        "1970-01-05: 0 red trains",
        "trial overlap: [259200000, 259200010) ms between train PR #101 run 10 attempt 1 and train PR #102 run 11 attempt 1",
    ] {
        assert!(output.lines().any(|actual| actual == line), "missing {line}: {output}");
    }
}

#[test]
fn experiment_report_refuses_incomplete_or_conflicting_capture() {
    let capture = comparison_fixture();
    for (args, diagnostic) in [
        (&["--experiment-end", END][..], "--facts"),
        (&["--facts", "@facts"][..], "--experiment-end"),
        (
            &["--experiment-end", END, "--facts", "@facts", "--last", "1"][..],
            "--last",
        ),
        (
            &[
                "--experiment-end",
                END,
                "--facts",
                "@facts",
                "--facts",
                "@facts",
            ][..],
            "duplicate --facts",
        ),
        (
            &[
                "--experiment-end",
                END,
                "--facts",
                "@facts",
                "--experiment-end",
                END,
            ][..],
            "duplicate --experiment-end",
        ),
        (
            &["--experiment-end", "1970-1-7", "--facts", "@facts"][..],
            "--experiment-end",
        ),
    ] {
        refuses(&capture, args, diagnostic);
    }
    for (path, value, diagnostic) in [
        ("/coverage_start_ms", json!(1), "coverage_start_ms"),
        ("/coverage_end_ms", json!(6 * DAY - 1), "coverage_end_ms"),
        ("/ci_attempts/0/started_at_ms", Value::Null, "started_at_ms"),
        ("/ci_attempts/0/ended_at_ms", json!(-11), "ended_at_ms"),
        ("/ci_attempts/0/run_id", json!(0), "run_id"),
        ("/ci_attempts/0/attempt", json!("1"), "attempt"),
        ("/ci_attempts/0/head", json!("A".repeat(40)), "head"),
        ("/ci_attempts/0/conclusion", json!("pending"), "conclusion"),
        (
            "/ci_attempts/0/registered_train/head",
            json!(OTHER_HEAD),
            "full_train_pr",
        ),
        (
            "/ci_attempts/8/conclusion",
            json!("success"),
            "run 10 attempt 1",
        ),
        ("/landings/0/merge_sha", Value::Null, "merge_sha"),
        (
            "/landings/0/included_parts/0/item_keys/0",
            json!("unqualified"),
            "item_keys",
        ),
        ("/landings/3/head", json!(OTHER_HEAD), "landing #101"),
    ] {
        let mut changed = capture.clone();
        *changed.pointer_mut(path).unwrap() = value;
        refuses(&changed, FLAGS, diagnostic);
    }
}

#[test]
fn experiment_report_shows_empty_denominator_and_no_overlap() {
    for (second_pr, first_start, first_end, second_start, second_end) in [
        (102, TRIAL, TRIAL + 10, TRIAL + 10, TRIAL + 20),
        (101, TRIAL, TRIAL + 10, TRIAL + 5, TRIAL + 20),
        (102, -15, -5, -10, -1),
    ] {
        let capture = facts(
            vec![
                attempt(10, 1, 101, first_start, first_end, "success"),
                attempt(11, 1, second_pr, second_start, second_end, "success"),
            ],
            vec![],
        );
        let output = report(&capture);
        assert!(output.contains("baseline: 0 batches (0.000/h), 0 items (0.000/h), 0 test attempts, unavailable attempts per landed batch"), "{output}");
        assert!(output.contains("trial overlap: none"), "{output}");
    }
}

#[test]
fn experiment_report_uses_bound_production_selector_facts() {
    let start = TRIAL + 100;
    let end = start + 50;
    let train = attempt(20, 1, 201, start, end, "failure");
    let mut labeled = attempt(21, 1, 202, start, end, "failure");
    labeled["head_ref"] = json!("ordinary-name");
    labeled["labels"] = json!(["ci-full"]);
    let mut unregistered = labeled.clone();
    unregistered["run_id"] = json!(22);
    unregistered["event_pr"] = json!(203);
    unregistered["registered_train"] = Value::Null;
    unregistered["full_train_pr"] = Value::Null;
    let mut part = unregistered.clone();
    part["run_id"] = json!(23);
    part["labels"] = json!(["ci-full", "land-part"]);
    part["full_selected"] = json!(false);
    let mut manual = unregistered.clone();
    manual["run_id"] = json!(24);
    manual["event"] = json!("workflow_dispatch");
    manual["event_pr"] = Value::Null;
    manual["base_ref"] = json!("");
    manual["head_ref"] = json!("");
    manual["labels"] = json!([]);
    let mut other_base = train.clone();
    other_base["run_id"] = json!(25);
    other_base["base_ref"] = json!("other-base");
    other_base["full_selected"] = json!(false);
    other_base["full_train_pr"] = Value::Null;
    let output = report(&facts(
        vec![train, labeled, unregistered, part, manual, other_base],
        vec![],
    ));
    assert!(
        output.contains("trial: 0 batches (0.000/h), 0 items (0.000/h), 6 test attempts"),
        "{output}"
    );
    assert!(output.contains("1970-01-04: 2 red trains"), "{output}");
    assert!(
        output.contains("train PR #201 run 20 attempt 1 and train PR #202 run 21 attempt 1"),
        "{output}"
    );
}

#[test]
fn legacy_report_last_preserves_stage_bottleneck_output() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = dir
        .path()
        .join(".local/state/plangraph/land-timeline.jsonl");
    std::fs::create_dir_all(ledger.parent().unwrap()).unwrap();
    let record = |subject, stage, start, end| {
        json!({"subject": subject, "head": HEAD,
        "stage": stage, "host": "fixture", "start": start, "end": end, "result": "success"})
    };
    let rows = [
        record("older", "review", 1, 6),
        record("train", "review", 10, 14),
        record("train", "ci:Tests", 16, 25),
        record("train", "merge", 27, 29),
    ];
    let bytes = rows.map(|row| row.to_string()).join("\n");
    std::fs::write(&ledger, &bytes).unwrap();
    let out = cli(dir.path(), &["--last", "1"]);
    assert!(out.status.success(), "{:?}", out.stderr);
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "train: 19s from writer done to merge, bottleneck ci:Tests 9s, idle 4s, path review > ci:Tests > merge\nslowest stage over 1 trains: ci:Tests 9s\n");
    assert_eq!(std::fs::read_to_string(ledger).unwrap(), bytes);
}
