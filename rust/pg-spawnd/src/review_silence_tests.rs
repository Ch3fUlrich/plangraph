use super::*;
use std::fs;

const NOW: f64 = 100_000.0;

/// When every leg is silent, preserve the ordered route as a fallback.
#[test]
fn alpha_regression_silence_keeps_a_fallback_route() {
    let mut plan = json!({"legs":[{"id":"a"},{"id":"b"}],"first_leg":{"id":"a"}});
    let original = plan.clone();
    let records: Vec<_> = ["a", "b"]
        .into_iter()
        .flat_map(|leg| {
            (0..3).map(move |n| silent(&format!("run-{leg}{n}"), f64::from(n + 1), leg))
        })
        .collect();
    super::suppress_silent(&mut plan, &records, NOW);
    assert_eq!(plan["first_leg"], original["first_leg"]);
    assert_eq!(plan["legs"], original["legs"]);
}

/// A terminal review record, in either the legacy or native format.
fn silent(id: &str, ago: f64, leg: &str) -> Value {
    json!({"role":"review", "run_id":id, "status":"failed",
        "ended":NOW-ago, "reason":"no_verdict", "chosen_leg":{"id":leg}})
}

/// Exercise the same filter used by automatic review routing.
fn blocked(records: &[Value]) -> bool {
    let mut plan = json!({"legs":[{"id":"a"},{"id":"b"}],"first_leg":{"id":"a"}});
    super::suppress_silent(&mut plan, records, NOW);
    plan["first_leg"]["id"] == "b"
}

/// Replaying an old run does not count it as another terminal outcome.
#[test]
fn review_silence_does_not_recount_a_retry_after_more_than_200_outcomes() {
    let first = silent("run-first", 300.0, "a");
    let mut records = vec![first.clone()];
    records.extend((0..205).map(|n| silent(&format!("run-other-{n}"), 200.0, "unrelated")));
    records.push(silent("run-second", 100.0, "a"));
    records.push(silent("run-distinct", 300.0, "a"));
    assert!(blocked(&records));
    records.pop();
    records.push(first);
    assert!(!blocked(&records));
}

/// A terminal write before the first route already has all earlier outcomes available.
#[test]
fn review_silence_reads_records_saved_before_first_route() {
    let state = tempfile::tempdir().unwrap();
    for n in 0..3 {
        let id = format!("run-{n}");
        let dir = state.path().join("runs").join(&id);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("record.json"),
            silent(&id, 100.0 - f64::from(n), "a").to_string(),
        )
        .unwrap();
    }
    assert!(blocked(&crate::records::list_runs(state.path())));
}

/// Suppression uses its own 24-hour window and expires without a fresh silence.
#[test]
fn review_silence_counts_a_record_23_hours_old() {
    let records = [
        silent("run-one", 23.0 * 3600.0, "a"),
        silent("run-two", 10.0, "a"),
        silent("run-three", 5.0, "a"),
    ];
    assert!(blocked(&records));
    let outside = silent("run-one", 24.0 * 3600.0 + 5.0, "a");
    assert!(!blocked(&[outside, records[1].clone(), records[2].clone()]));
    let mut plan = json!({"legs":[{"id":"a"},{"id":"b"}],"first_leg":{"id":"a"}});
    super::suppress_silent(&mut plan, &records, NOW + 24.0 * 3600.0 - 6.0);
    assert_eq!(plan["first_leg"]["id"], "b");
    plan = json!({"legs":[{"id":"a"},{"id":"b"}],"first_leg":{"id":"a"}});
    super::suppress_silent(&mut plan, &records, NOW + 24.0 * 3600.0 - 5.0);
    assert_eq!(plan["first_leg"]["id"], "a");
}

/// A native integer attempt count falls back to the chosen leg.
#[test]
fn review_silence_accepts_integer_attempts() {
    let mut newest = silent("run-three", 5.0, "a");
    newest["attempts"] = json!(1);
    assert!(blocked(&[
        silent("run-one", 20.0, "a"),
        silent("run-two", 10.0, "a"),
        newest,
    ]));
}

/// Muse terminal failures enter the same streak as other seats without verdicts.
#[test]
fn alpha_regression_muse_terminal_failures_suppress_the_leg() {
    let records = [
        ("timeout", "muse_timeout"),
        ("failed", "muse_exit"),
        ("failed", "muse_no_terminal_answer"),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (status, reason))| {
        let mut record = silent(&format!("run-{index}"), index as f64 + 1.0, "a");
        record["status"] = json!(status);
        record["reason"] = json!(reason);
        record
    })
    .collect::<Vec<_>>();
    assert!(blocked(&records));
}
