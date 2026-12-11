//! Train coverage and evidence from databases with different landing schemas.
use super::*;

#[test]
fn legacy_landing_without_acceptance_is_incomplete() {
    let train = train(Mode::PrMerge);
    let db = Connection::open(&train.db).unwrap();
    db.execute_batch(LEGACY).unwrap();
    let at = chrono::DateTime::parse_from_rfc3339("2026-11-21T12:00:00Z")
        .unwrap()
        .timestamp();
    db.execute(
        "INSERT INTO throughput_hourly VALUES('fixture/repo',?1,?1+3600,0,0)",
        [at],
    )
    .unwrap();
    let report = train.report();
    assert_eq!(train_row(&report)["parts_complete"], 0);
    assert!(train_row(&report)["accepted_parts"].is_null());
    db.execute(
        "INSERT INTO throughput_accept VALUES('fixture/repo',?1,?2,60,NULL,NULL,1)",
        rusqlite::params![train.landed, at],
    )
    .unwrap();
    assert_eq!(train_row(&train.report())["parts_complete"], 1);
}

#[test]
fn train_reports_landed_head_red_evidence_without_inventing_a_zero() {
    let train = train(Mode::PrMerge);
    train.collect("2026-11-22T00:00:00Z");
    assert!(train_row(&train.report())["red_runs"].is_null());
    let db = Connection::open(&train.db).unwrap();
    db.execute_batch("ALTER TABLE landing ADD COLUMN red_main INTEGER")
        .unwrap();
    assert!(train_row(&train.report())["red_runs"].is_null());
    for value in [0, 1] {
        db.execute("UPDATE landing SET red_main=?1 WHERE train='t'", [value])
            .unwrap();
        assert_eq!(train_row(&train.report())["red_runs"], value);
    }
}
