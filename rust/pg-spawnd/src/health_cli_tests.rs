use super::*;
use serde_json::json;
use std::path::Path;

#[test]
fn health_json_and_report_flags_help() {
    for args in [vec!["--help"], vec!["report", "--help"]] {
        let mut out = Vec::new();
        execute(args.into_iter().map(String::from).collect(), &mut out).unwrap();
        assert!(String::from_utf8(out).unwrap().contains("--baseline"));
    }
    assert_eq!(timestamp("1970-01-01T00:00:00Z").unwrap(), 0);
    assert_eq!(timestamp("1969-12-31T23:00:00-01:00").unwrap(), 0);
    assert!(timestamp("2024-02-29T00:00:00Z").is_ok());
    assert_eq!(timestamp("1970-01-01T01:00:00+01:00").unwrap(), 0);
    assert_eq!(
        timestamp("2026-11-02T10:30:00Z").unwrap() - timestamp("2026-10-30T10:30:00Z").unwrap(),
        259200
    );
}
#[test]
fn invalid_windows_and_duplicates() {
    for s in [
        "2026-02-29T00:00:00Z",
        "2026-01-01T24:00:00Z",
        "2026-01-01T00:00:00",
        "bad",
        "2026-01-01T00:00:00.1Z",
        "2026-01-01T00:00:00+24:00",
        "2026-01-01T00:00:60Z",
    ] {
        assert!(timestamp(s).is_err());
    }
    for args in [
        vec!["--json", "--json"],
        vec!["report", "--since"],
        vec!["--unknown"],
    ] {
        assert!(execute(
            args.into_iter().map(String::from).collect(),
            &mut Vec::new()
        )
        .is_err());
    }
}
#[test]
fn baseline_stored_private_not_symlink() {
    let dir = std::env::temp_dir().join(pg_worker_core::run::record::new_run_id());
    std::fs::create_dir(&dir).unwrap();
    baseline(&dir, 0, 1, &serde_json::json!({"version":1})).unwrap();
    let path = dir.join("reports/baseline-0-1.json");
    assert!(path.is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::{symlink, PermissionsExt};
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        symlink(&path, dir.join("reports/baseline-1-2.json")).unwrap();
        assert!(baseline(&dir, 1, 2, &Value::Null).is_err());
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn equal_and_inverted_cli_windows() {
    let dir = std::env::temp_dir().join(pg_worker_core::run::record::new_run_id());
    std::fs::create_dir_all(dir.join("evidence")).unwrap();
    let file = std::fs::File::create(dir.join("evidence/outcomes-2026-01.jsonl")).unwrap();
    file.set_len(16 * 1024 * 1024 + 1).unwrap();
    for until in ["2026-01-02T00:00:00Z", "2026-01-01T00:00:00Z"] {
        let error = execute(
            [
                "report",
                "--state",
                dir.to_str().unwrap(),
                "--since",
                "2026-01-02T00:00:00Z",
                "--until",
                until,
            ]
            .into_iter()
            .map(String::from)
            .collect(),
            &mut Vec::new(),
        )
        .unwrap_err();
        assert_eq!(error, "health report: InvalidWindow");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn report_prints_one_witness_collapse_alert_without_breaking_json() {
    let dir = std::env::temp_dir().join(pg_worker_core::run::record::new_run_id());
    let until = timestamp("1970-01-03T00:00:00Z").unwrap();
    for index in 0..18 {
        let id = format!("run-{index:032x}");
        let path = dir.join("runs").join(&id);
        std::fs::create_dir_all(&path).unwrap();
        let record = serde_json::json!({"run_id":id, "status":"completed",
            "ended":until - if index < 10 { 32400 } else { 10800 },
            "chosen_leg":{"id":"mimo-fixture"},
            "served_model":if index < 9 {"mimo/mimo-v2.6-pro"} else {"unwitnessed"},
            "witness_kind":if index < 9 {"response-side-gateway-call-log"} else {""}});
        std::fs::write(path.join("record.json"), record.to_string()).unwrap();
    }
    let args: Vec<String> = [
        "report",
        "--state",
        dir.to_str().unwrap(),
        "--since",
        "1970-01-02T12:00:00Z",
        "--until",
        "1970-01-03T00:00:00Z",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    let mut text = Vec::new();
    execute(args.clone(), &mut text).unwrap();
    assert_eq!(
        String::from_utf8(text)
            .unwrap()
            .lines()
            .filter(|line| line.starts_with("ALERT "))
            .count(),
        1
    );
    let mut args = args;
    args.push("--json".into());
    let mut text = Vec::new();
    execute(args, &mut text).unwrap();
    let report: Value = serde_json::from_slice(&text).unwrap();
    assert_eq!(report["witness_alerts"].as_array().unwrap().len(), 1);
    std::fs::remove_dir_all(dir).unwrap();
}

fn persist_run(state: &Path, slot: &str, record: &Value) {
    let path = state.join("runs").join(format!("run-{slot}"));
    std::fs::create_dir_all(&path).unwrap();
    std::fs::write(path.join("record.json"), record.to_string()).unwrap();
}

fn completed_review(id: i64, ended: i64, leg: &str, verdict: &str) -> Value {
    json!({
        "run_id": format!("run-review{id}"), "role": "review", "host": "fixture",
        "head_sha": format!("{id:040x}"), "status": "completed",
        "started": ended - 20, "ended": ended,
        "chosen_leg": {"id": leg}, "attempts": [{"leg": {"id": leg}, "status": "completed"}],
        "review_result": "verdict", "stdout_tail": format!("VERDICT: {verdict}")
    })
}

fn native_writer(slot: &str, review: &Value, leg: &str, verdict: &str, round: u32) -> Value {
    let mut reviews: Vec<Value> = (1..round)
        .map(|i| {
            json!({
                "run_id": format!("run-{slot}prior{i}"), "head": format!("{i:040x}"),
                "leg": leg, "verdict": "REQUEST_CHANGES", "host": "fixture"
            })
        })
        .collect();
    reviews.push(json!({
        "run_id": review["run_id"], "head": review["head_sha"],
        "leg": leg, "verdict": verdict, "host": "fixture"
    }));
    json!({
        "run_id": format!("run-{slot}"), "role": "implement", "run_kind": "native-codex",
        "status": "failed", "review_rounds": reviews.len(), "reviews": reviews
    })
}

fn run_acceptance_report(state: &Path, since: &str, until: &str, json: bool) -> String {
    let path = state.to_str().unwrap();
    let mut args = [
        "report", "--state", path, "--since", since, "--until", until,
    ]
    .map(String::from)
    .to_vec();
    if json {
        args.push("--json".into());
    }
    let mut out = Vec::new();
    execute(args, &mut out).unwrap();
    String::from_utf8(out).unwrap()
}

#[test]
fn review_acceptance_reports_rates_and_first_qualifying_window() {
    let state = tempfile::tempdir().unwrap();
    let since = "2026-11-24T12:00:00Z";
    let until = "2026-11-24T21:00:00Z";
    let start = timestamp(since).unwrap();
    let day = timestamp("2026-11-24T00:00:00Z").unwrap();
    let seat = "fixture-seat";
    let three_hours = 3 * 3600;

    for (bucket, count) in [(0, 20), (1, 20), (2, 10)] {
        for i in 0..count {
            let id = 100 + 20 * bucket + i;
            let ended = start + bucket * three_hours + 600 + 60 * i;
            let (verdict, round) = match (bucket, i) {
                (0, 12..=15) => ("ACCEPT", 2),
                (0, 16..=19) => ("ACCEPT", 3),
                (1, 0) => ("ACCEPT", 4),
                _ => ("REQUEST_CHANGES", 1),
            };
            let mut review = completed_review(id, ended, seat, verdict);
            review["attempts"] = json!([
                {"leg": {"id": "fixture-limited"}, "status": "limited"},
                {"leg": {"id": seat}, "status": "completed"},
                {"leg": {"id": "fixture-skipped"}, "status": "skipped"}
            ]);
            // The requested leg can be stale after fallback. The completed attempt served.
            review["chosen_leg"] = json!({"id": "fixture-limited"});
            let writer_slot = format!("writer{id}");
            let writer = native_writer(&writer_slot, &review, seat, verdict, round);
            persist_run(state.path(), &format!("review{id}"), &review);
            persist_run(state.path(), &writer_slot, &writer);
        }
    }

    let json_report = run_acceptance_report(state.path(), since, until, true);
    let report: Value = serde_json::from_str(&json_report).unwrap();
    let acceptance = &report["review_acceptance"];
    assert_eq!(acceptance["coverage"]["scope"], "local");
    assert_eq!(acceptance["coverage"]["complete"], false);
    let windows = acceptance["windows_3h"].as_array().unwrap();
    assert_eq!(windows.len(), 3);
    for (index, (verdicts, accepts, rate, median)) in [
        (20, 8, 0.4, Some(2.5)),
        (20, 1, 0.05, Some(4.0)),
        (10, 0, 0.0, None),
    ]
    .into_iter()
    .enumerate()
    {
        let window = &windows[index];
        let window_start = start + index as i64 * three_hours;
        assert_eq!(window["since"], window_start);
        assert_eq!(window["until"], window_start + three_hours);
        assert_eq!(window["seats"].as_object().unwrap().len(), 1);
        assert_eq!(
            window["seats"][seat],
            json!({
                "verdicts": verdicts, "accepts": accepts, "accept_rate": rate,
                "unknown_verdicts": 0, "known_accept_rounds": accepts, "median_rounds_to_accept": median
            })
        );
    }
    assert_eq!(
        acceptance["days"],
        json!([{
            "since": day, "until": day + 24 * 3600, "seats": {(seat): {
                "verdicts": 50, "accepts": 9, "accept_rate": 0.18,
                "unknown_verdicts": 0, "known_accept_rounds": 9, "median_rounds_to_accept": 3.0
            }}
        }])
    );

    let alerts = acceptance["alerts"].as_array().unwrap();
    assert_eq!(alerts.len(), 2);
    for (alert, bucket) in alerts.iter().zip([1, 2]) {
        let window_start = start + bucket * three_hours;
        assert_eq!(alert["kind"], "low_acceptance");
        assert_eq!(alert["leg"], seat);
        assert_eq!(alert["window_since"], window_start);
        let first_qualifying_at = (window_start + 600 + 9 * 60) as f64;
        assert_eq!(alert["at"].as_f64(), Some(first_qualifying_at));
    }

    let text_report = run_acceptance_report(state.path(), since, until, false);
    let mut lines = text_report.lines();
    let text_json: Value = serde_json::from_str(lines.next().unwrap()).unwrap();
    assert_eq!(text_json, report);
    let rate_alerts: Vec<_> = lines
        .filter(|line| line.starts_with("ALERT low_acceptance "))
        .collect();
    assert_eq!(rate_alerts.len(), alerts.len());
    for (line, count) in rate_alerts.into_iter().zip(["1/20", "0/10"]) {
        assert!(line.contains(seat) && line.contains(count), "{line}");
    }
    assert!(!text_report.contains("no_head_accepted"));
}

#[test]
fn review_acceptance_requires_local_exact_native_evidence() {
    let state = tempfile::tempdir().unwrap();
    let since = "2026-11-24T12:00:00Z";
    let until = "2026-11-24T15:00:00Z";
    let start = timestamp(since).unwrap();
    let unknown = [
        "legacy",
        "raw-only",
        "wrong-head",
        "wrong-leg",
        "wrong-run",
        "writer-copy",
        "keeper-bound",
        "non-native-writer",
        "conflicting-verdicts",
        "conflicting-legs",
        "conflicting-records",
    ];
    let excluded = [
        "origin-copy",
        "failed-attempt",
        "skipped-attempt",
        "outside-window",
    ];

    for (index, leg) in ["joined"]
        .into_iter()
        .chain(unknown)
        .chain(excluded)
        .enumerate()
    {
        let id = 200 + index as i64;
        let ended = if leg == "outside-window" {
            start + 3 * 3600
        } else {
            start + id
        };
        let mut review = completed_review(id, ended, leg, "ACCEPT");
        let writer_slot = format!("writer{id}");
        let mut writer = native_writer(&writer_slot, &review, leg, "ACCEPT", 2);
        match leg {
            "legacy" => {
                let record = review.as_object_mut().unwrap();
                for key in ["head_sha", "attempts", "stdout_tail"] {
                    record.remove(key);
                }
            }
            "wrong-head" => writer["reviews"][1]["head"] = json!("a".repeat(40)),
            "wrong-leg" => writer["reviews"][1]["leg"] = json!("other-leg"),
            "wrong-run" => writer["reviews"][1]["run_id"] = json!("run-other"),
            "writer-copy" => writer["overflow_remote"] = json!(true),
            "keeper-bound" => {
                review["request"] = json!({"verdict_binding": {"item_key": "plangraph:FIXTURE"}})
            }
            "non-native-writer" => writer["run_kind"] = json!("legacy"),
            "conflicting-verdicts" | "conflicting-legs" => {
                let other_slot = format!("otherwriter{id}");
                let mut other = native_writer(&other_slot, &review, leg, "ACCEPT", 2);
                if leg == "conflicting-verdicts" {
                    other["reviews"][1]["verdict"] = json!("REQUEST_CHANGES");
                } else {
                    other["reviews"][1]["leg"] = json!("other-leg");
                }
                persist_run(state.path(), &other_slot, &other);
            }
            "conflicting-records" => {
                let mut other = review.clone();
                other["head_sha"] = json!("b".repeat(40));
                persist_run(state.path(), "conflict", &other);
            }
            "origin-copy" => review["origin_receipt"] = json!(true),
            "failed-attempt" => review["attempts"][0]["status"] = json!("failed"),
            "skipped-attempt" => review["attempts"][0]["status"] = json!("skipped"),
            "joined" => persist_run(state.path(), "duplicate", &review),
            _ => {}
        }
        persist_run(state.path(), &format!("review{id}"), &review);
        if !matches!(leg, "legacy" | "raw-only") {
            persist_run(state.path(), &writer_slot, &writer);
        }
    }

    let output = run_acceptance_report(state.path(), since, until, true);
    let report: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(report["review_legs"]["raw-only"]["no_verdict"], 0);
    let acceptance = &report["review_acceptance"];
    assert_eq!(acceptance["alerts"], json!([]));
    let seats = &acceptance["windows_3h"][0]["seats"];
    assert_eq!(
        seats["joined"],
        json!({
            "verdicts": 1, "accepts": 1, "accept_rate": 1.0, "unknown_verdicts": 0,
            "known_accept_rounds": 1, "median_rounds_to_accept": 2.0
        })
    );
    for leg in unknown {
        assert_eq!(
            seats[leg],
            json!({
                "verdicts": 0, "accepts": 0, "accept_rate": null, "unknown_verdicts": 1,
                "known_accept_rounds": 0, "median_rounds_to_accept": null
            }),
            "{leg}"
        );
    }
    for leg in excluded {
        assert!(seats.get(leg).is_none(), "unexpected seat {leg}");
    }
    assert_eq!(acceptance["windows_3h"].as_array().unwrap().len(), 1);
    assert_eq!(acceptance["days"][0]["seats"], *seats);
}
