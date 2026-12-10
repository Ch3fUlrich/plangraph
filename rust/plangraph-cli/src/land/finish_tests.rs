//! The GO row text of `land-train finish` and where it goes.
use super::row::*;
use serde_json::json;

const HEAD: &str = "e4349e064cddfff602de2faa35210964061dee03";
const MERGE: &str = "2b6e677d927e33a0ad7217ea73e216fa9d09f46e";

fn go<'a>(keys: &'a [String], note: Option<&'a str>) -> Go<'a> {
    Go {
        pr: 1347,
        head: HEAD,
        merge: MERGE,
        ci_run: 47488100687,
        keys,
        note,
        migration: None,
        by: "written by plangraph land-train finish",
        time: "11:52",
    }
}

#[test]
fn the_next_decision_is_one_above_the_highest_in_the_log_and_changelog() {
    let log = "| D-7170 | plangraph | x |\n| D-7169 | plangraph | cites D-7146 |\n";
    let changelog = "- D-7171: newer here\n";
    assert_eq!(next_decision(&[log]), 7171);
    assert_eq!(next_decision(&[log, changelog]), 7172);
    assert_eq!(next_decision(&["no ids", "SD-99 is no id"]), 1);
}

#[test]
fn the_cell_has_the_grammar_go_row_check_reads() {
    let keys = vec!["plangraph:A".to_string(), "plangraph:B-2".to_string()];
    assert_eq!(
        go_cell(&go(&keys, Some("rollout done, schema 29"))),
        format!(
            "(11:52Z, date -u) GO #1347 GO-HEAD {HEAD} merged as {MERGE} (CI 47488100687 green; \
             rollout done, schema 29) GO-KEYS [plangraph:A,plangraph:B-2] written by plangraph \
             land-train finish."
        )
    );
    let one = vec!["plangraph:A".to_string()];
    assert!(go_cell(&go(&one, None)).contains("(CI 47488100687 green) GO-KEYS [plangraph:A] "));
    let mut with_mig = go(&one, None);
    with_mig.migration = Some(30);
    assert!(
        go_cell(&with_mig).contains("(CI 47488100687 green); MIGRATION 30; GO-KEYS [plangraph:A] ")
    );
    assert_eq!(
        table_row(7171, "plangraph", "cell"),
        "| D-7171 | plangraph | cell |"
    );
    assert_eq!(
        changelog_line(7171, "plangraph", &go(&one, None)),
        "- D-7171: GO row for plangraph PR #1347 (merge 2b6e677d9, head e4349e064, CI run \
         47488100687 green), written by plangraph land-train finish; go-row check accept; 1 key."
    );
}

#[test]
fn free_text_cannot_break_the_table_or_add_a_second_key_block() {
    assert!(plain_text("--note", "rollout done, schema 29").is_ok());
    for bad in ["a | b", "two\nlines", "GO-KEYS [x:y]", "NO GO after all"] {
        assert!(plain_text("--note", bad).is_err(), "{bad}");
    }
}

#[test]
fn the_row_goes_right_below_the_table_separator_and_the_line_above_the_newest_entry() {
    let log = "# Decisions log\n\n| id | project | decision |\n|---|---|---|\n| D-7170 | plangraph | old |\n";
    assert_eq!(
        insert_row(log, "| D-7171 | plangraph | new |").unwrap(),
        "# Decisions log\n\n| id | project | decision |\n|---|---|---|\n| D-7171 | plangraph | new |\n| D-7170 | plangraph | old |\n"
    );
    assert!(insert_row("# no table\n", "| D-1 | p | c |").is_err());
    let changelog = "# CHANGELOG (frozen)\n- D-7170: old\n- D-7169: older\n";
    assert_eq!(
        insert_changelog(changelog, "- D-7171: new").unwrap(),
        "# CHANGELOG (frozen)\n- D-7171: new\n- D-7170: old\n- D-7169: older\n"
    );
    assert!(insert_changelog("# empty\n", "- D-1: x").is_err());
}

#[test]
fn a_deploy_spec_becomes_the_evidence_reference() {
    assert_eq!(
        deploy_ref("host=build-1,unit=plangraph-keeper.service").unwrap(),
        json!({"host": "build-1", "unit": "plangraph-keeper.service", "is_active": "active"})
    );
    assert_eq!(
        deploy_ref("unit=pg,host=h,is_active=installed").unwrap()["is_active"],
        "installed"
    );
    for bad in [
        "host=h",
        "unit=u",
        "host=,unit=u",
        "host=h,unit=u,is_active=maybe",
        "host=h,unit=u,x=1",
    ] {
        assert!(deploy_ref(bad).is_err(), "{bad}");
    }
}

#[test]
fn the_flags_come_from_the_command_line_and_the_environment_and_default_to_a_dry_run() {
    use crate::land::finish_cli::parse;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().to_str().unwrap();
    let argv = |extra: &[&str]| {
        let mut argv: Vec<String> = [
            "--pr",
            "1347",
            "--previous-main",
            MERGE,
            "--data-repo",
            path,
            "--repo",
            path,
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        argv.extend(extra.iter().map(|s| s.to_string()));
        argv
    };
    let env =
        |name: &str| (name == "PG_LAND_KEEPER_ROUTER").then(|| "pgk-router --json".to_string());
    let dry = parse(&argv(&[]), &env).unwrap();
    assert!(!dry.apply && dry.deploys.is_empty());
    assert_eq!(dry.keeper_router, ["pgk-router", "--json"]);
    assert_eq!(dry.data_workflow, "router-tests.yml");
    assert!(dry.repo.is_absolute() && dry.data_repo.is_absolute());
    let apply = parse(
        &argv(&[
            "--apply",
            "--deploy",
            "host=h,unit=u",
            "--deploy",
            "host=g,unit=v",
            "--keeper-l1",
            "pgk-l1",
        ]),
        &env,
    )
    .unwrap();
    assert!(apply.apply);
    assert_eq!(apply.deploys.len(), 2);
    assert_eq!(apply.keeper_l1, ["pgk-l1"]);
    let no_env = |_: &str| None;
    type Env<'a> = &'a dyn Fn(&str) -> Option<String>;
    let cases: [(&[&str], Env); 5] = [
        (&["--deploy", "host=h,unit=u"], &env),
        (&[], &no_env),
        (&["--note", "a | b"], &env),
        (&["--deploy", "host=h"], &env),
        (&["--force"], &env),
    ];
    for (extra, env) in cases {
        let error = parse(&argv(extra), env).err().unwrap_or_default();
        assert!(error.starts_with("usage"), "{extra:?}: {error}");
    }
    let short = ["--pr", "1", "--previous-main", "abc", "--data-repo", path].map(String::from);
    assert!(parse(&short, &env)
        .err()
        .unwrap_or_default()
        .contains("full 40-hex"));
}
