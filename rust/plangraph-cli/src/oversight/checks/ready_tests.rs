use super::*;

struct Fixture {
    main: String,
    red: String,
    train: String,
    conclusion: &'static str,
    mergeable: Value,
}

impl Github for Fixture {
    fn pages(&mut self, endpoint: &str, _: Option<&str>) -> Result<Vec<Value>, String> {
        Ok(if endpoint.contains("check-runs") {
            vec![
                json!({"head_sha": self.red, "name":"ci-gate", "status":"completed",
                "conclusion":self.conclusion,"app":{"id":10},"completed_at":"1970-01-01T00:10:00Z"}),
            ]
        } else {
            Vec::new()
        })
    }

    fn page(&mut self, endpoint: &str, field: Option<&str>) -> Result<Vec<Value>, String> {
        self.pages(endpoint, field)
    }

    fn log(&mut self, _: u64) -> Result<String, String> {
        Err("no logs in this fixture".into())
    }

    fn rerun(&mut self, _: u64) -> Result<(), String> {
        Err("no reruns in this fixture".into())
    }

    fn value(&mut self, endpoint: &str) -> Result<Value, String> {
        Ok(match endpoint {
            "branches/main" => json!({"commit":{"sha":self.main}}),
            "branches/main/protection/required_status_checks" => {
                json!({"checks":[{"context":"waiting", "app_id":10},{"context":"ci-gate", "app_id":10}]})
            }
            "pulls/2" => {
                json!({"head":{"sha":self.red},"state":"open","mergeable":self.mergeable,"draft":false})
            }
            "pulls/9" => {
                json!({"head":{"sha":self.train},"state":"open","mergeable":null,"draft":false})
            }
            path if path.starts_with("compare/") => {
                // Every other accepted head diverged from main and the train.
                assert!(path.ends_with(&self.main) || path.ends_with(&self.train));
                json!({"status":"diverged"})
            }
            _ => panic!("unexpected fixture read {endpoint}"),
        })
    }
}

#[test]
fn the_projection_uses_exact_heads_and_keeps_missing_prs_in_the_overdue_list() {
    let main = "a".repeat(40);
    let draft = "b".repeat(40);
    let red = "c".repeat(40);
    let absent = "d".repeat(40);
    let train = "e".repeat(40);
    let expired = "f".repeat(40);
    let mut source = Fixture {
        main: main.clone(),
        red: red.clone(),
        train: train.clone(),
        conclusion: "failure",
        mergeable: json!(true),
    };
    let receipts = [
        main,
        draft.clone(),
        red.clone(),
        absent,
        train.clone(),
        expired.clone(),
    ]
    .into_iter()
    .map(|head| {
        (
            head,
            Receipt {
                at: 100,
                ..Receipt::default()
            },
        )
    })
    .collect();
    let pulls = vec![
        json!({"number":1,"base":{"ref":"main"},"draft":true,"head":{"sha":draft}}),
        json!({"number":2,"base":{"ref":"main"},"draft":false,"head":{"sha":red}}),
        json!({"number":9,"base":{"ref":"main"},"head":{"ref":"land/train-fixture",
            "sha":train,"repo":{"full_name":"owner/repo"}}}),
    ];
    let dir = tempfile::tempdir().unwrap();
    let rows = project(
        dir.path(),
        "owner/repo",
        &mut source,
        pulls,
        Projection {
            receipts,
            uncounted: &BTreeSet::from([expired]),
            frozen: &BTreeMap::new(),
        },
        3760,
    )
    .unwrap();
    assert_eq!(rows.len(), 5);
    assert_eq!(rows.iter().filter(|row| row.alarm()).count(), 5);
    assert!(rows
        .iter()
        .any(|row| matches!(&row.status, Status::Red(2, check) if check == "ci-gate")));
    assert!(rows
        .iter()
        .any(|row| matches!(row.status, Status::NoPullRequest)));
    assert!(rows
        .iter()
        .any(|row| matches!(row.status, Status::Draft(1))));
    assert!(rows
        .iter()
        .any(|row| row.head == train && matches!(row.status, Status::Pending(9))));
    assert!(rows
        .iter()
        .any(|row| matches!(row.status, Status::ReviewUncounted)));
}

#[test]
fn a_landed_train_delivers_its_frozen_part_even_after_the_part_pr_moves() {
    let old_part = "f".repeat(40);
    let moved_part = "b".repeat(40);
    let merged_train = "a".repeat(40);
    let mut source = Fixture {
        main: merged_train.clone(),
        red: "c".repeat(40),
        train: merged_train.clone(),
        conclusion: "failure",
        mergeable: json!(true),
    };
    let dir = tempfile::tempdir().unwrap();
    let rows = project(
        dir.path(),
        "owner/repo",
        &mut source,
        vec![json!({"number":1,"draft":true,"head":{"sha":moved_part}})],
        Projection {
            receipts: BTreeMap::from([(
                old_part.clone(),
                Receipt {
                    at: 100,
                    ..Receipt::default()
                },
            )]),
            uncounted: &BTreeSet::new(),
            frozen: &BTreeMap::from([(merged_train, vec![old_part])]),
        },
        3760,
    )
    .unwrap();
    assert!(rows.is_empty());
}

#[test]
fn reports_the_exact_paths_of_a_conflicting_merge_without_changing_head() {
    let directory = tempfile::tempdir().unwrap();
    let repo = directory.path();
    let git = |args: &[&str]| {
        let result = pg_worker_core::git_test_support::command(repo)
            .env("GIT_AUTHOR_NAME", "Fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
            .env("GIT_COMMITTER_NAME", "Fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-b", "main", "-q"]);
    let file = repo.join("conflicted file");
    std::fs::write(&file, "base\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "base"]);
    git(&["branch", "part"]);
    std::fs::write(&file, "main\n").unwrap();
    git(&["commit", "-qam", "main"]);
    let base = git(&["rev-parse", "HEAD"]);
    git(&["switch", "-q", "part"]);
    std::fs::write(&file, "part\n").unwrap();
    git(&["commit", "-qam", "part"]);
    let head = git(&["rev-parse", "HEAD"]);
    assert_eq!(conflict_paths(repo, &base, &head), ["conflicted file"]);
    assert_eq!(git(&["rev-parse", "HEAD"]), head);
    assert!(git(&["status", "--porcelain"]).is_empty());
}

#[test]
fn a_green_gate_is_ready_when_the_pull_is_mergeable_and_pending_while_unknown() {
    let head = "c".repeat(40);
    let mut source = Fixture {
        main: "a".repeat(40),
        red: head.clone(),
        train: "b".repeat(40),
        conclusion: "success",
        mergeable: json!(true),
    };
    let repo = tempfile::tempdir().unwrap();
    let pull = json!({"number":2,"draft":false,"head":{"sha":head}});
    let mut required = Some(vec![("ci-gate".into(), Some(10))]);
    assert!(matches!(
        pull_status(repo.path(), &mut source, &pull, &head, &mut required).unwrap(),
        (Status::Ready(2), Some(600))
    ));
    source.mergeable = Value::Null;
    assert!(matches!(
        pull_status(repo.path(), &mut source, &pull, &head, &mut required).unwrap(),
        (Status::Pending(2), None)
    ));
}
