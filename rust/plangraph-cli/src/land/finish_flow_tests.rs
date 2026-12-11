//! `land-train finish` end to end: real git for both repositories, a fake GitHub, keeper and clock.
use super::*;
use std::fs;

#[path = "finish_trailer_tests.rs"]
mod trailer_tests;

const HEAD: &str = "e4349e064cddfff602de2faa35210964061dee03";
const MERGE: &str = "2b6e677d927e33a0ad7217ea73e216fa9d09f46e";
const PREVIOUS: &str = "12300331d1b52f27eb96895a15eb1177c289b2bd";
const LOG: &str = "# Decisions log\n\n| id | project | decision |\n|---|---|---|\n| D-7170 | plangraph | old row |\n";
const CHANGES: &str = "# CHANGELOG (frozen)\n- D-7170: old line\n";

fn sh_git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

struct Fixture {
    _dir: tempfile::TempDir,
    train: PathBuf,
    data: PathBuf,
    origin: PathBuf,
}

/// A train checkout whose origin names `o/plangraph`, and a data clone of a bare `o/router-data`.
fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let train = dir.path().join("train");
    let origin = dir.path().join("o/router-data.git");
    let seed = dir.path().join("seed");
    let data = dir.path().join("data");
    for path in [&train, &seed] {
        fs::create_dir_all(path).unwrap();
        sh_git(path, &["init", "-q", "-b", "main"]);
    }
    sh_git(
        &train,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/o/plangraph.git",
        ],
    );
    fs::create_dir_all(seed.join("router/docs")).unwrap();
    fs::write(seed.join(row::DECISIONS_LOG), LOG).unwrap();
    fs::write(seed.join(row::CHANGELOG), CHANGES).unwrap();
    for (key, value) in [("user.name", "t"), ("user.email", "t@example.test")] {
        sh_git(&seed, &["config", key, value]);
    }
    sh_git(&seed, &["add", "-A"]);
    sh_git(&seed, &["commit", "-qm", "seed"]);
    sh_git(
        dir.path(),
        &[
            "clone",
            "-q",
            "--bare",
            seed.to_str().unwrap(),
            origin.to_str().unwrap(),
        ],
    );
    sh_git(
        dir.path(),
        &[
            "clone",
            "-q",
            origin.to_str().unwrap(),
            data.to_str().unwrap(),
        ],
    );
    for (key, value) in [("user.name", "t"), ("user.email", "t@example.test")] {
        sh_git(&data, &["config", key, value]);
    }
    Fixture {
        _dir: dir,
        train,
        data,
        origin,
    }
}

struct Fake {
    calls: Vec<Vec<String>>,
    pr_state: &'static str,
    run: Run,
    check: Result<String, String>,
    data_checks: Outcome,
    /// The branch whose open data PR (with its number) `gh api .../pulls?state=open` lists.
    open_pr: Option<(&'static str, u64)>,
    /// Keys the keeper shows done.
    done: Vec<&'static str>,
    /// A key whose close-merged fails.
    close_fails: Option<&'static str>,
    /// Raised keeper Postgres schema version returned by `train_migration_rise`.
    migration: Option<u32>,
}

impl Fake {
    fn new() -> Fake {
        Fake {
            calls: Vec::new(),
            pr_state: "MERGED",
            run: Run {
                id: 47488100687,
                status: "completed".into(),
                conclusion: "success".into(),
                head_sha: HEAD.into(),
                updated_at: String::new(),
            },
            check: Ok("accept\n".into()),
            data_checks: Outcome::Green {
                detail: "run=5 conclusion=success".into(),
            },
            open_pr: None,
            done: Vec::new(),
            close_fails: None,
            migration: None,
        }
    }
    fn called(&self, words: &[&str]) -> bool {
        self.calls
            .iter()
            .any(|call| words.iter().all(|w| call.iter().any(|a| a == w)))
    }
}

impl Host for Fake {
    fn run(&mut self, command: Command) -> Result<String, String> {
        let mut call = vec![command.get_program().to_string_lossy().into_owned()];
        call.extend(command.get_args().map(|a| a.to_string_lossy().into_owned()));
        self.calls.push(call.clone());
        let has = |w: &str| call.iter().any(|a| a == w);
        match call[0].as_str() {
            "git" => RealHost.run(command),
            "gh" if call.iter().any(|a| a.contains("pulls?state=open&head=")) => {
                Ok(match self.open_pr {
                    Some((branch, pr))
                        if call.iter().any(|a| a.ends_with(&format!(":{branch}"))) =>
                    {
                        format!(r#"[{{"number":{pr}}}]"#)
                    }
                    _ => "[]".into(),
                })
            }
            "gh" if has("view") => Ok(format!(
                r#"{{"state":"{}","baseRefName":"main","headRefName":"batch/t","headRefOid":"{HEAD}","mergeCommit":{{"oid":"{MERGE}"}}}}"#,
                self.pr_state
            )),
            "gh" if has("POST") => Ok(r#"{"number":894}"#.into()),
            "gh" if has("PATCH") => Ok("{}".into()),
            "gh" if has("PUT") => Ok(r#"{"merged":true,"sha":"x"}"#.into()),
            "keeper-router" if has("go-row") => self.check.clone(),
            "keeper-router" if has("show") => {
                let state = if self.done.iter().any(|k| has(k)) {
                    "done"
                } else {
                    "open"
                };
                Ok(format!("{} | title\nstate {state} | kind lane\n", call[2]))
            }
            "keeper-router" if has("close-merged") && self.close_fails.is_some_and(&has) => {
                Err("refused: keeper unavailable".into())
            }
            "keeper-router" if has("close-merged") => Ok("closed: merged on main\n".into()),
            "keeper-l1" if has("evidence") => Ok("evidence recorded\n".into()),
            _ if has("-c") && call.iter().any(|a| a.contains("train_migration_rise")) => {
                Ok(serde_json::to_string(&self.migration).unwrap())
            }
            _ if has("-c") => {
                Ok(r#"["plangraph:CI-WAIT-RETURNS-WHEN-CI-ENDS","plangraph:B"]"#.into())
            }
            _ => Err(format!("unexpected call {call:?}")),
        }
    }
    fn tests_run(&mut self, slug: &str, branch: &str, head: &str) -> Result<Option<Run>, String> {
        assert_eq!((slug, branch, head), ("o/plangraph", "batch/t", HEAD));
        Ok(Some(self.run.clone()))
    }
    fn wait_pr(&mut self, slug: &str, pr: u64, workflow: &str, _: Duration) -> Outcome {
        self.calls.push(vec![
            "wait".into(),
            slug.into(),
            pr.to_string(),
            workflow.into(),
        ]);
        std::mem::replace(
            &mut self.data_checks,
            Outcome::Timeout {
                detail: "asked twice".into(),
            },
        )
    }
    fn time(&self) -> String {
        "11:52".into()
    }
}

fn args(fx: &Fixture, apply: bool) -> Finish {
    Finish {
        pr: 1347,
        previous_main: PREVIOUS.into(),
        repo: fx.train.clone(),
        data_repo: fx.data.clone(),
        deploys: vec![row::deploy_ref("host=build-1,unit=plangraph-keeper.service").unwrap()],
        note: Some("rollout done, schema 29".into()),
        by: "written by plangraph land-train finish".into(),
        project: None,
        keeper_router: vec!["keeper-router".into()],
        keeper_l1: vec!["keeper-l1".into()],
        data_workflow: "router-tests.yml".into(),
        data_deadline: Duration::from_secs(60),
        apply,
    }
}

fn origin_branches(fx: &Fixture) -> String {
    sh_git(
        &fx.origin,
        &["for-each-ref", "--format=%(refname:short)", "refs/heads"],
    )
}

#[test]
fn a_dry_run_reads_and_checks_the_row_but_writes_nothing() {
    let fx = fixture();
    let mut host = Fake::new();
    let lines = finish(&args(&fx, false), &mut host).unwrap();
    let text = lines.join("\n");
    assert!(text.starts_with("DRY-RUN D-7171 GO #1347 keys=2"), "{text}");
    assert!(text.contains(&format!(
        "row: | D-7171 | plangraph | (11:52Z, date -u) GO #1347 GO-HEAD {HEAD} merged as {MERGE} \
         (CI 47488100687 green; rollout done, schema 29) GO-KEYS \
         [plangraph:CI-WAIT-RETURNS-WHEN-CI-ENDS,plangraph:B] written by plangraph land-train finish. |"
    )), "{text}");
    assert!(
        text.contains("would close plangraph:B with D-7171 unless it is done"),
        "{text}"
    );
    assert!(host.called(&["go-row", "check", "--head", HEAD, "--exclude", PREVIOUS]));
    for write in [
        &["worktree"][..],
        &["push"],
        &["POST"],
        &["evidence"],
        &["close-merged"],
    ] {
        assert!(
            !host.called(write),
            "dry run made a {write:?} call: {:?}",
            host.calls
        );
    }
    assert_eq!(origin_branches(&fx), "main");
}

#[test]
fn apply_lands_the_row_through_a_data_pr_then_writes_evidence_and_closes_every_key() {
    let fx = fixture();
    let mut host = Fake::new();
    let lines = finish(&args(&fx, true), &mut host).unwrap();
    let text = lines.join("\n");
    assert!(
        text.contains("merged o/router-data PR #894 (land/d7171-go-1347)"),
        "{text}"
    );
    // The data branch on the remote carries the row as the newest entry of both files.
    let branch = "land/d7171-go-1347";
    let log = sh_git(
        &fx.origin,
        &["show", &format!("{branch}:{}", row::DECISIONS_LOG)],
    );
    let rows: Vec<&str> = log.lines().filter(|l| l.starts_with("| D-")).collect();
    assert!(
        rows[0].starts_with("| D-7171 | plangraph | (11:52Z, date -u) GO #1347 "),
        "{log}"
    );
    assert_eq!(rows[1], "| D-7170 | plangraph | old row |");
    let changes = sh_git(
        &fx.origin,
        &["show", &format!("{branch}:{}", row::CHANGELOG)],
    );
    assert!(
        changes
            .lines()
            .nth(1)
            .unwrap()
            .starts_with("- D-7171: GO row for plangraph PR #1347"),
        "{changes}"
    );
    assert!(host.called(&[
        "POST",
        "repos/o/router-data/pulls",
        &format!("head={branch}"),
        "base=main"
    ]));
    assert!(host.called(&["wait", "o/router-data", "894", "router-tests.yml"]));
    let data_head = sh_git(&fx.origin, &["rev-parse", branch]);
    assert!(host.called(&[
        "PUT",
        "repos/o/router-data/pulls/894/merge",
        "merge_method=merge",
        &format!("sha={data_head}")
    ]));
    for key in ["plangraph:CI-WAIT-RETURNS-WHEN-CI-ENDS", "plangraph:B"] {
        let evidence = host
            .calls
            .iter()
            .find(|c| c[..3] == ["keeper-l1", "evidence", key] && c[4] == "deploy")
            .unwrap_or_else(|| panic!("no evidence for {key}: {:?}", host.calls));
        assert_eq!(
            serde_json::from_str::<Value>(&evidence[6]).unwrap(),
            serde_json::json!({"host": "build-1", "unit": "plangraph-keeper.service", "is_active": "active"})
        );
        assert!(host.called(&["keeper-router", "close-merged", key, "D-7171", "--apply"]));
        assert!(
            text.contains(&format!("closed {key}: closed: merged on main")),
            "{text}"
        );
    }
    // The temporary worktree and the local branch are gone; the data checkout stays on main.
    assert_eq!(
        sh_git(&fx.data, &["worktree", "list"]).lines().count(),
        1,
        "worktree left"
    );
    assert_eq!(sh_git(&fx.data, &["branch", "--list", branch]), "");
    assert_eq!(
        sh_git(&fx.data, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "main"
    );
}

#[test]
fn a_refused_go_row_or_unready_train_writes_nothing() {
    let fx = fixture();
    let mut refused = Fake::new();
    refused.check =
        Err("refuse: go_row_keys_missing: trailered keys left out of GO-KEYS: plangraph:C".into());
    let error = finish(&args(&fx, true), &mut refused).unwrap_err();
    assert!(
        error.contains("go-row check refused D-7171: refuse: go_row_keys_missing"),
        "{error}"
    );
    assert!(!refused.called(&["worktree"]) && !refused.called(&["close-merged"]));

    let mut open = Fake::new();
    open.pr_state = "OPEN";
    assert!(finish(&args(&fx, true), &mut open)
        .unwrap_err()
        .contains("is not merged into main"));

    let mut red = Fake::new();
    red.run.conclusion = "failure".into();
    let error = finish(&args(&fx, true), &mut red).unwrap_err();
    assert!(
        error.contains("is not green: run=47488100687 status=completed conclusion=failure"),
        "{error}"
    );
    assert_eq!(origin_branches(&fx), "main");
}

#[test]
fn red_data_checks_leave_the_data_pr_open_and_close_nothing() {
    let fx = fixture();
    let mut host = Fake::new();
    host.data_checks = Outcome::Red {
        detail: "run=5 conclusion=failure".into(),
    };
    let error = finish(&args(&fx, true), &mut host).unwrap_err();
    assert!(
        error.contains(
            "data PR #894 checks red: run=5 conclusion=failure; left open, the next run merges it"
        ),
        "{error}"
    );
    assert!(
        !host.called(&["PUT"]) && !host.called(&["evidence"]) && !host.called(&["close-merged"])
    );
    assert!(
        origin_branches(&fx).contains("land/d7171-go-1347"),
        "the PR branch stays for the open PR"
    );
    assert_eq!(
        sh_git(&fx.data, &["branch", "--list", "land/d7171-go-1347"]),
        ""
    );
}

#[cfg(test)]
#[path = "finish_resume_tests.rs"]
mod resume_tests;
