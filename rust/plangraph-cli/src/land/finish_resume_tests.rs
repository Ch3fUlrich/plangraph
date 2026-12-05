//! A rerun of `land-train finish` continues where the last run stopped.
use super::*;

const BRANCH: &str = "land/d7171-go-1347";
const KEY_A: &str = "plangraph:CI-WAIT-RETURNS-WHEN-CI-ENDS";
const KEY_B: &str = "plangraph:B";

/// Commit a change to `path` on the data repository's main and push it.
fn land_on_main(fx: &Fixture, path: &str, change: impl Fn(&str) -> String) {
    let file = fx.data.join(path);
    let text = fs::read_to_string(&file).unwrap();
    fs::write(&file, change(&text)).unwrap();
    sh_git(&fx.data, &["commit", "-qam", "another row"]);
    sh_git(&fx.data, &["push", "-q", "origin", "main"]);
}

fn go_rows(fx: &Fixture) -> usize {
    sh_git(
        &fx.origin,
        &["show", &format!("main:{}", row::DECISIONS_LOG)],
    )
    .matches("GO #1347 ")
    .count()
}

#[test]
fn a_rerun_after_a_red_data_pr_merges_that_pr_and_keeps_its_decision() {
    let fx = fixture();
    let mut first = Fake::new();
    first.data_checks = Outcome::Red {
        detail: "run=5 conclusion=failure".into(),
    };
    assert!(finish(&args(&fx, true), &mut first).is_err());
    let pushed = sh_git(&fx.origin, &["rev-parse", BRANCH]);
    // Another session lands D-7175 meanwhile: a fresh row would now take D-7176.
    land_on_main(&fx, row::DECISIONS_LOG, |log| {
        log.replace(
            "|---|---|---|\n",
            "|---|---|---|\n| D-7175 | plangraph | other |\n",
        )
    });
    let mut second = Fake::new();
    second.open_prs = r#"[{"number":894}]"#;
    let text = finish(&args(&fx, true), &mut second).unwrap().join("\n");
    assert!(
        text.starts_with(
            "APPLY D-7171 GO #1347 keys=2 (row pushed on land/d7171-go-1347, PR not merged)"
        ),
        "{text}"
    );
    assert!(
        !second.called(&["worktree"]) && !second.called(&["POST"]),
        "{:?}",
        second.calls
    );
    assert!(second.called(&["wait", "o/router-data", "894"]));
    let sha = format!("sha={pushed}");
    assert!(second.called(&["PUT", "repos/o/router-data/pulls/894/merge", &sha]));
    for key in [KEY_A, KEY_B] {
        assert!(second.called(&["close-merged", key, "D-7171"]), "{key}");
    }
    assert_eq!(
        sh_git(&fx.origin, &["rev-parse", BRANCH]),
        pushed,
        "no second push"
    );
}

#[test]
fn a_rerun_after_the_row_merged_closes_only_the_open_keys_without_a_second_row() {
    let fx = fixture();
    let mut first = Fake::new();
    first.close_fails = Some(KEY_B);
    let error = finish(&args(&fx, true), &mut first).unwrap_err();
    assert!(
        error.contains(&format!("FAIL {KEY_B}: close-merged: refused")),
        "{error}"
    );
    // The data PR merged: its row is on main now.
    sh_git(&fx.data, &["fetch", "-q", "origin"]);
    sh_git(
        &fx.data,
        &["merge", "-q", "--no-edit", &format!("origin/{BRANCH}")],
    );
    sh_git(&fx.data, &["push", "-q", "origin", "main"]);
    assert_eq!(go_rows(&fx), 1);
    let mut second = Fake::new();
    second.done = vec![KEY_A];
    let text = finish(&args(&fx, true), &mut second).unwrap().join("\n");
    assert!(
        text.starts_with("APPLY D-7171 GO #1347 keys=2 (row already on main)"),
        "{text}"
    );
    assert!(text.contains(&format!("already done {KEY_A}")), "{text}");
    assert!(
        text.contains(&format!("closed {KEY_B}: closed: merged on main")),
        "{text}"
    );
    assert!(
        second.called(&["go-row", "check", "--row"]),
        "the merged cell is checked again"
    );
    assert!(!second.called(&["close-merged", KEY_A]));
    assert!(second.called(&["close-merged", KEY_B, "D-7171", "--apply"]));
    for write in [&["worktree"][..], &["POST"], &["PUT"], &["push"]] {
        assert!(!second.called(write), "rerun made a {write:?} call");
    }
    assert_eq!(go_rows(&fx), 1, "one GO row for the train");
}

#[test]
fn a_dry_run_names_the_stage_it_would_resume_from() {
    let fx = fixture();
    let mut first = Fake::new();
    first.data_checks = Outcome::Timeout {
        detail: "deadline 60s".into(),
    };
    assert!(finish(&args(&fx, true), &mut first).is_err());
    let text = finish(&args(&fx, false), &mut Fake::new())
        .unwrap()
        .join("\n");
    assert!(
        text.starts_with("DRY-RUN D-7171 GO #1347 keys=2 (row pushed on land/d7171-go-1347"),
        "{text}"
    );
    assert!(
        text.contains("cell: (11:52Z, date -u) GO #1347 GO-HEAD "),
        "{text}"
    );
}
