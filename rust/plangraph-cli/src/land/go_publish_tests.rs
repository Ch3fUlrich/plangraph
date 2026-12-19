use super::*;
use crate::land::build_tests::{g, Fx};
use crate::wait::Outcome;
use std::process::Command;

#[derive(Default)]
struct RowHost {
    closed: bool,
    merged: Option<String>,
}

impl Host for RowHost {
    /// Only the expected GitHub operations are needed after reading the local branch.
    fn run(&mut self, command: Command) -> Result<String, String> {
        assert_eq!(command.get_program(), "gh");
        let args: Vec<_> = command
            .get_args()
            .map(|arg| arg.to_str().unwrap())
            .collect();
        if args.iter().any(|arg| arg.contains("pulls?state=open")) {
            return Ok(r#"[{"number":3}]"#.into());
        }
        if args.contains(&"PATCH") {
            self.closed = true;
            return Ok("{}".into());
        }
        assert!(args.contains(&"PUT"), "{args:?}");
        self.merged = args
            .iter()
            .find_map(|arg| arg.strip_prefix("sha="))
            .map(str::to_owned);
        Ok(r#"{"merged":true}"#.into())
    }

    fn tests_run(
        &mut self,
        _: &str,
        _: &str,
        _: &str,
    ) -> Result<Option<crate::wait_ci::Run>, String> {
        unreachable!()
    }

    fn wait_pr(&mut self, _: &str, _: u64, _: &str, _: std::time::Duration) -> Outcome {
        Outcome::Green {
            detail: String::new(),
        }
    }

    fn time(&self) -> String {
        unreachable!()
    }
}

/// Start a row on old main, then merge the newer protected decisions main into the row branch.
#[test]
fn computed_publication_handles_row_branches_updated_from_main() {
    let fx = Fx::new();
    let root = fx.path();
    let mut evidence = crate::land::go_verify_tests::green();
    evidence.manifest = "a".repeat(64);
    let initial = "# Decisions\n\n| id | project | decision |\n|---|---|---|\n| D-41 | fixture | existing |\n";
    std::fs::create_dir_all(root.join("router/docs")).unwrap();
    std::fs::write(root.join(DECISIONS_LOG), initial).unwrap();
    g(root, &["add", DECISIONS_LOG]);
    g(root, &["commit", "-qm", "initial decisions"]);
    let old_main = fx.base();
    let row = rows::table_row(42, "fixture", &cell(&evidence, &["fixture:READY".into()]));
    let introduced = fx.commit(
        &old_main,
        DECISIONS_LOG,
        &rows::insert_row(initial, &row).unwrap(),
    );
    let tip = fx.commit(&old_main, "log.txt", "protected main advanced\n");
    g(root, &["update-ref", "refs/heads/main", &tip]);
    let current = row_branch(42, evidence.pr, &tip, &row);
    let stale = row_branch(42, evidence.pr, &old_main, &row);
    g(root, &["switch", "-qc", &stale, &introduced]);
    g(root, &["merge", "-q", "--no-edit", "main"]);
    g(root, &["switch", "-qc", &current, "main"]);
    g(root, &["merge", "-q", "--no-edit", &introduced]);
    let head = g(root, &["rev-parse", "HEAD"]);
    g(root, &["remote", "add", "origin", "."]);
    let f = Finish {
        pr: evidence.pr,
        repo: root.into(),
        data_repo: root.into(),
        previous_main: String::new(),
        deploys: vec![],
        note: None,
        by: String::new(),
        project: None,
        keeper_router: vec![],
        keeper_l1: vec![],
        data_workflow: String::new(),
        data_deadline: std::time::Duration::ZERO,
        apply: true,
    };
    let mut host = RowHost::default();
    stale_rows::close(
        &f,
        &mut host,
        "fixture/decisions",
        &current,
        &tip,
        &evidence,
    )
    .unwrap();
    assert!(host.closed, "the stale merge-updated row PR was left open");
    assert_eq!(
        publish_row(
            &f,
            &mut host,
            "fixture/decisions",
            &current,
            42,
            &tip,
            initial,
            &row,
            &mut |_| Ok(())
        )
        .unwrap(),
        3
    );
    assert_eq!(host.merged.as_deref(), Some(head.as_str()));
    let unrelated = fx.commit(&head, "shared.txt", "unrelated branch edit\n");
    assert!(stale_rows::row_fork(root, &tip, &unrelated)
        .unwrap()
        .is_none());
}

/// The exact serialized row survives read-back and a reused decision ID is refused.
#[test]
fn computed_row_readback_binds_the_ci_attempt() {
    let mut e = crate::land::go_verify_tests::green();
    e.manifest = "a".repeat(64);
    e.replay.manifest.clone_from(&e.manifest);
    e.delta.as_mut().unwrap().manifest.clone_from(&e.manifest);
    let keys = vec!["name:READY".to_owned()];
    let decision = cell(&e, &keys);
    let row = rows::table_row(42, "name", &decision);
    assert_eq!(readback(&row, "name", &decision, &e).unwrap(), Some(42));
    e.approvals[0].computed = computed(&decision, &e.repo).unwrap();
    assert!(go_verify::verify(&e, &Pins::protected().unwrap()).is_empty());
    let mut newer = e.clone();
    newer.ci.attempt += 1;
    newer.ci.latest_attempt += 1;
    for job in &mut newer.ci.jobs {
        job.attempt += 1;
    }
    assert_eq!(
        go_verify::verify(&newer, &Pins::protected().unwrap())[0].code,
        "approval_missing"
    );
    assert_eq!(
        readback(&row, "name", &cell(&newer, &keys), &newer).unwrap(),
        None
    );
    let duplicate = format!("{row}\n| D-42 | name | unrelated |");
    assert!(readback(&duplicate, "name", &decision, &e).is_err());
}

/// A moved decisions tip gets a fresh branch even if it allocated no new decision ID.
#[test]
fn computed_publication_branch_changes_with_its_bound_snapshot() {
    let row = rows::table_row(42, "fixture", "GO #7");
    let first = row_branch(42, 7, &"a".repeat(40), &row);
    assert_eq!(first, row_branch(42, 7, &"a".repeat(40), &row));
    assert_ne!(first, row_branch(42, 7, &"b".repeat(40), &row));
    assert_ne!(first, row_branch(42, 7, &"a".repeat(40), "another row"));
}
