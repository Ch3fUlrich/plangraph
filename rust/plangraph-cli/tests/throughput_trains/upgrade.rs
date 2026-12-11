//! Compatibility and idempotence of old acceptance rows.
use super::*;

#[test]
fn a_database_of_the_first_collector_reports_its_history_before_and_after_an_upgrade() {
    let train = train(Mode::PrMerge);
    Connection::open(&train.db)
        .unwrap()
        .execute_batch(LEGACY)
        .unwrap();
    let history = |report: &Value| {
        let quota = report["quota"].as_array().unwrap();
        let q = quota.iter().find(|r| r["provider"] == "codex").unwrap();
        assert_eq!(q["quota_headroom_percent"], 42.0, "{report}");
        let model = report["models"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["model"] == "old-model")
            .unwrap();
        assert_eq!(model["tokens_per_landed_commit"], 100.0, "{report}");
        assert_eq!(
            report["days"][0]["accept_to_main_seconds"], 900.0,
            "{report}"
        );
    };
    // Reporting before any collection with the new binary works from the old tables.
    history(&train.report());
    // After collection the old samples are carried into the new tables, not lost.
    train.collect("2026-11-22T00:00:00Z");
    let report = train.report();
    let quota = report["quota"].as_array().unwrap();
    assert!(
        quota
            .iter()
            .any(|r| r["provider"] == "codex" && r["quota_headroom_percent"] == 42.0),
        "{report}"
    );
    let models = report["models"].as_array().unwrap();
    assert!(models.iter().any(|m| m["model"] == "old-model"), "{report}");
    assert!(
        models.iter().any(|m| m["model"] == "fixture-model"),
        "{report}"
    );
}

#[test]
fn recollecting_a_landing_does_not_count_a_migrated_legacy_acceptance_twice() {
    let train = train(Mode::PrMerge);
    let connection = Connection::open(&train.db).unwrap();
    connection.execute_batch(LEGACY).unwrap();
    // The first collector counted the landing once, under its landed SHA.
    connection
        .execute(
            "INSERT INTO throughput_accept VALUES('fixture/repo',?1,1763683300,900,'old-model',500,12)",
            [&train.landed],
        )
        .unwrap();
    train.collect("2026-11-22T00:00:00Z");
    train.collect("2026-11-22T00:00:00Z");
    let per_landing: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM throughput_accept_part WHERE sha=?1",
            [&train.landed],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        per_landing, 6,
        "six verified parts replace the legacy sample"
    );
    let report = train.report();
    assert_eq!(train_row(&report)["accepted_parts"], 6, "{report}");
    let commits: u64 = report["models"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["model"] == "fixture-model")
        .map(|m| m["landed_commits"].as_u64().unwrap())
        .sum();
    assert_eq!(commits, 12, "{report}");
}

#[test]
fn a_part_that_arrives_on_its_own_does_not_displace_its_trains_row() {
    let train = train(Mode::TestedFastForward);
    train.collect("2026-11-22T00:00:00Z");
    // The earlier window is collected again: the first-parent arrivals of the parts see the same heads.
    train.collect("2026-11-21T11:00:00Z");
    let connection = Connection::open(&train.db).unwrap();
    let on_landing: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM throughput_accept_part WHERE sha=?1",
            [&train.landed],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(on_landing, 6);
}

#[test]
fn a_single_fast_forward_tip_keeps_its_landed_timestamp_and_wait() {
    let train = train(Mode::TestedFastForward);
    output(dated(&train.repo, "2026-11-21T16:00:00Z").args([
        "commit",
        "-q",
        "--allow-empty",
        "-m",
        "single part",
    ]));
    let tip = git(&train.repo, &["rev-parse", "HEAD"]).trim().to_owned();
    let writer = train.runs.join("run-single-part");
    fs::create_dir(&writer).unwrap();
    fs::write(
        writer.join("record.json"),
        json!({
            "run_id": "run-single-part", "run_kind": "native-codex", "final_head": tip,
            "review": {"verdict":"ACCEPT", "head":tip, "accepted_at":"2026-11-21T15:00:00Z"}
        })
        .to_string(),
    )
    .unwrap();
    let connection = Connection::open(&train.db).unwrap();
    connection.execute(
        "INSERT INTO landing VALUES('fixture/repo',?1,'single','[7]','2026-11-21T16:00:00Z','2026-11-21T18:00:00Z',0,0,0,'tested-ff')",
        [&tip],
    ).unwrap();
    train.collect("2026-11-22T00:00:00Z");
    train.collect("2026-11-21T17:00:00Z");
    let tip_wait: (i64, i64) = connection
        .query_row(
            "SELECT landed,seconds FROM throughput_accept_part WHERE repo='fixture/repo' AND head=?1",
            [&tip],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    let landed = chrono::DateTime::parse_from_rfc3339("2026-11-21T18:00:00Z")
        .unwrap()
        .timestamp();
    assert_eq!(tip_wait, (landed, 10800));
}

#[test]
fn collecting_an_unrelated_window_does_not_bring_a_retired_legacy_sample_back() {
    let train = train(Mode::PrMerge);
    let connection = Connection::open(&train.db).unwrap();
    connection.execute_batch(LEGACY).unwrap();
    connection
        .execute(
            "INSERT INTO throughput_accept VALUES('fixture/repo',?1,1763683300,900,'old-model',500,12)",
            [&train.landed],
        )
        .unwrap();
    train.collect("2026-11-22T00:00:00Z");
    // A window with no landing at all, collected afterwards.
    train.collect_window("2026-11-23T00:00:00Z", "2026-11-24T00:00:00Z");
    let rows: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM throughput_accept_part WHERE sha=?1",
            [&train.landed],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(rows, 6, "the retired legacy row stayed retired");
    let legacy: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM throughput_accept_part WHERE legacy=1 AND sha=?1",
            [&train.landed],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(legacy, 0);
}

#[test]
fn a_stored_wait_survives_a_collection_of_an_unrelated_window() {
    let train = train(Mode::PrMerge);
    let connection = Connection::open(&train.db).unwrap();
    connection.execute_batch(LEGACY).unwrap();
    // A landing the new collector cannot join (its commit is not in the repository) with a stored 900 s wait.
    connection
        .execute(
            "INSERT INTO landing VALUES('fixture/repo','1111111111111111111111111111111111111111','old','[1]','2026-11-21T03:00:00Z','2026-11-21T04:00:00Z',0,0,0,'tested-ff')",
            [],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO throughput_accept VALUES('fixture/repo','1111111111111111111111111111111111111111',1763697600,900,'old-model',500,5)",
            [],
        )
        .unwrap();
    train.collect("2026-11-22T00:00:00Z");
    train.collect_window("2026-11-23T00:00:00Z", "2026-11-24T00:00:00Z");
    let report = train.report();
    let old = report["trains"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["train"] == "old")
        .unwrap();
    assert_eq!(old["accepted_parts"], 1, "{report}");
    assert_eq!(old["accept_to_main_seconds"], 900.0, "{report}");
    assert_eq!(old["parts_complete"], 0, "{report}");
}
