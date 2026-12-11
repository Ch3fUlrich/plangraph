//! Part membership and partial coverage in landed Git history.
use super::*;

#[test]
fn a_landing_with_no_earlier_landing_has_no_verified_base_and_its_ff_train_is_flagged_incomplete() {
    let train = train(Mode::TestedFastForward);
    // Remove the earlier landing: nothing bounds the fast-forwarded train from below.
    Connection::open(&train.db)
        .unwrap()
        .execute("DELETE FROM landing WHERE train='t0'", [])
        .unwrap();
    train.collect("2026-11-22T00:00:00Z");
    let report = train.report();
    // The one part that arrived under the landed SHA is reported, and the train is flagged as not verified.
    assert_eq!(train_row(&report)["accepted_parts"], 1, "{report}");
    assert_eq!(train_row(&report)["parts_complete"], 0, "{report}");
}

#[test]
fn a_landing_takes_only_the_parts_after_the_latest_landing_in_its_ancestry() {
    let train = train(Mode::PrMerge);
    // An intervening landing whose clock is later than the train's: the base is still the one in the ancestry.
    let connection = Connection::open(&train.db).unwrap();
    git(
        &train.repo,
        &["checkout", "-q", "-b", "other", &train.heads[0]],
    );
    output(dated(&train.repo, "2026-11-21T10:00:00Z").args([
        "commit",
        "-q",
        "--allow-empty",
        "-m",
        "unrelated",
    ]));
    let unrelated = git(&train.repo, &["rev-parse", "HEAD"]).trim().to_owned();
    git(&train.repo, &["checkout", "-q", "main"]);
    // Not an ancestor of main: it must never be taken for a base or a landing of this history.
    connection
        .execute(
            "INSERT INTO landing VALUES('fixture/repo',?1,'t9','[9]','2026-11-21T08:00:00Z','2026-11-21T11:30:00Z',0,0,0,'tested-ff')",
            [&unrelated],
        )
        .unwrap();
    train.collect("2026-11-22T00:00:00Z");
    let report = train.report();
    assert_eq!(train_row(&report)["accepted_parts"], 6, "{report}");
    assert_eq!(
        report["trains"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|t| t["train"] == "t9")
            .count(),
        1,
        "listed as a landing: {report}"
    );
    let on_unrelated: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM throughput_accept_part WHERE sha=?1",
            [&unrelated],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        on_unrelated, 0,
        "a landing off the selected main ref joins nothing"
    );
}

#[test]
fn an_accepted_head_that_reached_main_on_its_own_is_not_a_part_of_the_next_merge_train() {
    let train = train_with(Mode::PrMerge, true, &[]);
    train.collect("2026-11-22T00:00:00Z");
    let report = train.report();
    assert_eq!(
        train_row(&report)["accepted_parts"],
        6,
        "the merge's own base excludes it: {report}"
    );
    assert_eq!(train_row(&report)["parts_complete"], 1, "{report}");
}

#[test]
fn a_fast_forward_range_holding_more_accepted_heads_than_parts_stays_unverified() {
    let train = train_with(Mode::TestedFastForward, true, &[]);
    train.collect("2026-11-22T00:00:00Z");
    let report = train.report();
    // Seven accepted heads lie between the earlier landing and this one, the lander recorded six parts.
    assert_eq!(train_row(&report)["parts_complete"], 0, "{report}");
    assert!(
        train_row(&report)["accepted_parts"].as_u64().unwrap_or(0) < 6,
        "{report}"
    );
}

#[test]
fn a_part_without_a_review_record_leaves_the_train_incomplete_and_unattributed_to_others() {
    let train = train_with(Mode::TestedFastForward, false, &[2]);
    train.collect("2026-11-22T00:00:00Z");
    let report = train.report();
    // Five of the six part heads have their review: five rows, and the train is not complete.
    assert_eq!(train_row(&report)["accepted_parts"], 5, "{report}");
    assert_eq!(train_row(&report)["parts_complete"], 0, "{report}");
}

#[test]
fn a_train_with_no_review_record_at_all_is_never_complete() {
    for mode in [Mode::PrMerge, Mode::TestedFastForward] {
        let train = train_with(mode, false, &[0, 1, 2, 3, 4, 5]);
        train.collect("2026-11-22T00:00:00Z");
        let report = train.report();
        assert_eq!(train_row(&report)["parts_complete"], 0, "{report}");
        assert!(train_row(&report)["accepted_parts"].is_null(), "{report}");
    }
}
