use super::*;

const CAUSE: &str = "harness_not_found opencode /usr/bin:/bin";

#[test]
fn two_distinct_seats_with_one_cause_raise_one_alert() {
    let dir = tempfile::tempdir().unwrap();
    assert!(note(dir.path(), "run-aa", CAUSE, 1000).is_empty());
    let alert = note(dir.path(), "run-bb", CAUSE, 1600)
        .into_iter()
        .next()
        .expect("second seat alerts");
    assert_eq!(alert["seats"], json!(["run-aa", "run-bb"]));
    assert!(
        note(dir.path(), "run-cc", CAUSE, 1700).is_empty(),
        "one alert per window"
    );
    let alerts = fs::read_to_string(dir.path().join("alerts.jsonl")).unwrap();
    assert_eq!(alerts.lines().count(), 1);
}

#[test]
fn a_retried_booking_keeps_the_first_terminal_time_and_never_counts_twice() {
    let dir = tempfile::tempdir().unwrap();
    assert!(note(dir.path(), "run-aa", CAUSE, 1000).is_empty());
    assert!(note(dir.path(), "run-aa", CAUSE, 1010).is_empty());
    assert!(!dir.path().join("alerts.jsonl").exists());
    // run-aa ended at 1000: a seat booked at 3000 is outside its 30-minute window, even if
    // run-aa is rebooked just before it.
    assert!(note(dir.path(), "run-aa", CAUSE, 2999).is_empty());
    assert!(note(dir.path(), "run-bb", CAUSE, 3000).is_empty());
    assert!(!dir.path().join("alerts.jsonl").exists());
}

fn permutations(items: &[usize]) -> Vec<Vec<usize>> {
    if items.len() <= 1 {
        return vec![items.to_vec()];
    }
    let mut all = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let mut rest = items.to_vec();
        rest.remove(index);
        for mut tail in permutations(&rest) {
            tail.insert(0, *item);
            all.push(tail);
        }
    }
    all
}

fn alerts_after(order: &[usize], seats: &[(&str, i64)]) -> Vec<(i64, Vec<String>)> {
    let dir = tempfile::tempdir().unwrap();
    for index in order {
        note(dir.path(), seats[*index].0, CAUSE, seats[*index].1);
    }
    let text = fs::read_to_string(dir.path().join("alerts.jsonl")).unwrap_or_default();
    let mut rows: Vec<(i64, Vec<String>)> = text
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .map(|v| {
            let ids = v["seats"]
                .as_array()
                .unwrap()
                .iter()
                .map(|i| i.as_str().unwrap().to_owned());
            (v["ts"].as_i64().unwrap(), ids.collect())
        })
        .collect();
    rows.sort();
    rows
}

fn announcements(order: &[usize], seats: &[(&str, i64)]) -> usize {
    let dir = tempfile::tempdir().unwrap();
    order
        .iter()
        .flat_map(|index| note(dir.path(), seats[*index].0, CAUSE, seats[*index].1))
        .count()
}

#[test]
fn an_incident_is_announced_once_whichever_seat_joins_it_late() {
    // Seats ended at 1000, 1100 and 1200: one incident however they arrive, so one announcement
    // (booking 1100, 1200, 1000 used to announce it twice: its first seat moved).
    let seats = [("run-a", 1000), ("run-b", 1100), ("run-c", 1200)];
    for order in permutations(&[0, 1, 2]) {
        assert_eq!(announcements(&order, &seats), 1, "order {order:?}");
    }
    // Extending the incident at its end keeps one announcement as well.
    let more = [
        ("run-a", 1000),
        ("run-b", 1100),
        ("run-c", 1200),
        ("run-d", 1300),
    ];
    for order in permutations(&[0, 1, 2, 3]) {
        assert_eq!(announcements(&order, &more), 1, "order {order:?}");
    }
}

/// An announcement keeps the pair that caused it even when later seats move both timestamps.
#[test]
fn an_announced_seat_pair_survives_changes_to_both_timestamps() {
    let seats = [
        ("run-a", 1001),
        ("run-b", 2500),
        ("run-c", 2801),
        ("run-d", 1000),
    ];
    assert_eq!(announcements(&[0, 1, 2, 3], &seats), 1);
}

/// A previously announced pair can disappear from the current incidents and later reappear.
#[test]
fn a_returning_incident_keeps_its_announcement() {
    let seats = [
        ("run-a", 1000),
        ("run-b", 1001),
        ("run-c", 2801),
        ("run-d", 2802),
    ];
    let dir = tempfile::tempdir().unwrap();
    let pairs: Vec<_> = [2, 3, 1, 0]
        .into_iter()
        .flat_map(|index| note(dir.path(), seats[index].0, CAUSE, seats[index].1))
        .map(|row| row["seats"].clone())
        .collect();
    assert_eq!(
        pairs,
        [
            json!(["run-c", "run-d"]),
            json!(["run-b", "run-c"]),
            json!(["run-a", "run-b"]),
        ]
    );
}

#[test]
fn every_final_incident_is_announced_and_only_a_true_interim_pair_is_extra() {
    // The middle two seats can form an incident before the earlier seat is known.
    // Every final pair must also have its own announcement.
    let four = [
        ("run-a", 1000),
        ("run-b", 1001),
        ("run-c", 2801),
        ("run-d", 2802),
    ];
    let final_pairs = std::collections::BTreeSet::from([
        json!(["run-a", "run-b"]).to_string(),
        json!(["run-c", "run-d"]).to_string(),
    ]);
    let interim_pair = json!(["run-b", "run-c"]);
    for order in permutations(&[0, 1, 2, 3]) {
        let dir = tempfile::tempdir().unwrap();
        let pairs: Vec<_> = order
            .iter()
            .flat_map(|index| note(dir.path(), four[*index].0, CAUSE, four[*index].1))
            .map(|row| row["seats"].clone())
            .collect();
        let final_announcements: std::collections::BTreeSet<_> = pairs
            .iter()
            .filter(|pair| **pair != interim_pair)
            .map(Value::to_string)
            .collect();
        assert_eq!(
            final_announcements, final_pairs,
            "order {order:?}: {pairs:?}"
        );
    }
}

#[test]
fn the_alert_file_is_the_same_in_every_booking_order() {
    // Review case: seats ended at 1000, 1001, 2801 and 2802. 1001 and 2801 are 1800 s apart, but
    // the incidents are [1000, 1001] and [2801, 2802] whichever order the seats were booked in.
    let four = [
        ("run-a", 1000),
        ("run-b", 1001),
        ("run-c", 2801),
        ("run-d", 2802),
    ];
    let expected = vec![
        (1001, vec!["run-a".to_owned(), "run-b".to_owned()]),
        (2802, vec!["run-c".to_owned(), "run-d".to_owned()]),
    ];
    let orders = permutations(&[0, 1, 2, 3]);
    assert_eq!(orders.len(), 24);
    for order in orders {
        assert_eq!(alerts_after(&order, &four), expected, "order {order:?}");
    }
    // The earlier three-seat case: one incident [1000, 2800], 2801 starts a new window.
    let three = [("run-a", 1000), ("run-b", 2800), ("run-c", 2801)];
    for order in permutations(&[0, 1, 2]) {
        let rows = alerts_after(&order, &three);
        assert_eq!(
            rows,
            vec![(2800, vec!["run-a".to_owned(), "run-b".to_owned()])],
            "order {order:?}"
        );
    }
}

#[test]
fn a_reported_incident_never_spans_more_than_one_window() {
    let dir = tempfile::tempdir().unwrap();
    assert!(note(dir.path(), "run-a", CAUSE, 1000).is_empty());
    let alert = note(dir.path(), "run-b", CAUSE, 2500)
        .into_iter()
        .next()
        .expect("1500 s apart is one incident");
    assert_eq!(alert["seats"], json!(["run-a", "run-b"]));
    // 4000 is 1500 s after 2500 but 3000 s after the incident's first seat: not part of it
    assert!(note(dir.path(), "run-c", CAUSE, 4000).is_empty());
    let alerts = fs::read_to_string(dir.path().join("alerts.jsonl")).unwrap();
    assert_eq!(alerts.lines().count(), 1, "{alerts}");
}

#[test]
fn the_window_is_by_terminal_time_whichever_seat_is_booked_first() {
    let dir = tempfile::tempdir().unwrap();
    // The later seat is booked first: 2000 s apart is outside the 30 minutes.
    assert!(note(dir.path(), "run-late", CAUSE, 3000).is_empty());
    assert!(note(dir.path(), "run-early", CAUSE, 1000).is_empty());
    assert!(!dir.path().join("alerts.jsonl").exists());
    // 1000 s apart in reverse arrival order is a repeat.
    assert!(!note(dir.path(), "run-mid", CAUSE, 2000).is_empty());
}

#[test]
fn other_causes_and_old_seats_raise_nothing() {
    let dir = tempfile::tempdir().unwrap();
    assert!(note(dir.path(), "run-aa", "provider usage limit", 0).is_empty());
    assert!(note(dir.path(), "run-bb", CAUSE, 10).is_empty());
    assert!(note(dir.path(), "run-cc", "provider usage limit", 4000).is_empty());
}

#[test]
fn concurrent_seats_leave_one_incident_with_every_seat() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().to_owned();
    let handles: Vec<_> = (0..6)
        .map(|n| {
            let path = path.clone();
            std::thread::spawn(move || {
                note(&path, &format!("run-{n:02x}"), CAUSE, 1000 + n);
            })
        })
        .collect();
    for handle in handles {
        handle.join().unwrap();
    }
    let text = fs::read_to_string(path.join("alerts.jsonl")).unwrap();
    assert_eq!(text.lines().count(), 1, "{text}");
    let alert: Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
    assert_eq!(alert["seats"].as_array().unwrap().len(), 6, "{text}");
}

/// A negative verdict from a completed seat can accompany a failing tool exit.
#[test]
fn beta_regression_completed_nonzero_negative_verdict_is_not_booked() {
    let dir = tempfile::tempdir().unwrap();
    let mut record = json!({
        "run_id": format!("run-{}", "a".repeat(32)),
        "status": "completed", "exit_code": 1, "ended": 1000,
        "stdout_tail": "VERDICT: REQUEST_CHANGES\n"
    });
    let evaluate = |record: &Value| {
        super::super::outcome::evaluate_seat_record(1, 1, &"a".repeat(40), &[], record, None)
    };
    book(dir.path(), &evaluate(&record), &record);
    let log = dir.path().join("no_verdict.jsonl");
    assert!(!log.exists());
    record["stdout_tail"] = json!("Tool failed before answering");
    book(dir.path(), &evaluate(&record), &record);
    assert_eq!(rows(&log).len(), 1);
}
