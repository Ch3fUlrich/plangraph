use super::*;
use crate::ci_watch::github::Github;
use serde_json::{json, Value};

use crate::land::go_verify_tests::{codes, green};

struct Forge {
    moved: bool,
    reads: usize,
    jobs: Vec<Value>,
    run: Value,
    statuses: Vec<Value>,
    pr: u64,
}

impl Forge {
    fn new() -> Self {
        let e = green();
        let jobs =
            e.ci.jobs
                .iter()
                .enumerate()
                .map(|(id, job)| {
                    json!({"id": id + 1, "name": job.name, "conclusion": job.conclusion,
                   "run_attempt": 2, "run_id": 5, "head_sha": e.head,
                   "labels": ["self-hosted"]})
                })
                .collect::<Vec<_>>();
        Self {
            moved: false,
            reads: 0,
            jobs,
            pr: 9,
            statuses: vec![json!({
                "context": "ci-full", "state": "success", "creator": {"id": 11},
                "description": format!("run 5 attempt 2 tree {}", e.tree)
            })],
            run: json!({"id": 5, "run_attempt": 2, "head_sha": e.head,
                        "head_branch": "train", "repository": {"full_name": e.repo},
                        "head_repository": {"full_name": e.repo},
                        "event": "pull_request", "path": ".github/workflows/tests.yml"}),
        }
    }
}

impl Github for Forge {
    fn pages(&mut self, endpoint: &str, field: Option<&str>) -> Result<Vec<Value>, String> {
        if field == Some("jobs") {
            assert_eq!(
                endpoint,
                format!(
                    "actions/runs/{}/attempts/{}/jobs?per_page=100",
                    self.run["id"], self.run["run_attempt"]
                )
            );
            return Ok(self.jobs.clone());
        }
        self.page(endpoint, field)
    }

    fn page(&mut self, endpoint: &str, field: Option<&str>) -> Result<Vec<Value>, String> {
        assert_eq!(
            endpoint,
            format!(
                "commits/{}/statuses?per_page=100",
                self.run["head_sha"].as_str().unwrap()
            )
        );
        assert_eq!(field, None);
        Ok(self.statuses.clone())
    }

    fn log(&mut self, _: u64) -> Result<String, String> {
        unreachable!()
    }

    fn rerun(&mut self, _: u64) -> Result<(), String> {
        unreachable!()
    }

    fn value(&mut self, endpoint: &str) -> Result<Value, String> {
        let e = green();
        let run_path = format!("actions/runs/{}", self.run["id"]);
        if endpoint == run_path
            || endpoint == format!("{run_path}/attempts/{}", self.run["run_attempt"])
        {
            return Ok(self.run.clone());
        }
        if endpoint == "git/ref/heads/main" {
            return Ok(json!({"object":{"sha": e.base}}));
        }
        assert_eq!(endpoint, format!("pulls/{}", self.pr));
        self.reads += 1;
        let head = if self.moved && self.reads > 1 {
            json!("c".repeat(40))
        } else {
            self.run["head_sha"].clone()
        };
        Ok(
            json!({"number": self.pr, "head":{"sha": head, "ref": "train", "repo":{"full_name": e.repo}},
            "base":{"sha": e.base, "ref": "main", "repo":{"full_name": e.repo}}}),
        )
    }
}

fn fixture(forge: &mut Forge) -> Result<Evidence, String> {
    let e = green();
    from_forge(forge, e, 11)
}

fn from_forge(forge: &mut Forge, e: Evidence, publisher: u64) -> Result<Evidence, String> {
    let target = Target {
        repo: &e.repo,
        pr: forge.pr,
        run: e.ci.run_id,
        attempt: e.ci.attempt,
        publisher,
    };
    collect(forge, target, |observed| {
        Ok(Local {
            replay: e.replay.clone(),
            tree: e.tree.clone(),
            workflow_sha256: e.ci.workflow_sha256.clone(),
            approvals: e.approvals.clone(),
            delta: e.delta.clone(),
            changed_paths: e.changed_paths.clone(),
            main: Answer {
                tip: observed.main_tip.clone(),
                state: e.main.clone(),
                runs: vec![],
                bound_t: 0,
                at: 0,
            },
            keeper_schema: e.keeper_schema.clone(),
        })
    })
}

#[test]
fn collects_verifiable_evidence_and_deduplicates_deliveries() {
    let mut gh = Forge::new();
    let original = fixture(&mut gh).unwrap();
    assert!(codes(&original).is_empty());
    gh.jobs.push(gh.jobs[0].clone());
    assert_eq!(fixture(&mut gh).unwrap(), original);
}

/// A successful exact-head full dispatch proves the checked-out tree without commit statuses.
#[test]
fn collects_exact_full_dispatch_without_statuses() {
    let mut gh = Forge::new();
    gh.run["event"] = json!("workflow_dispatch");
    gh.run["status"] = json!("completed");
    gh.run["conclusion"] = json!("success");
    gh.statuses.clear();
    let evidence = fixture(&mut gh).unwrap();
    assert_eq!(evidence.ci.event, "workflow_dispatch");
    assert_eq!(evidence.ci.tree, evidence.tree);
    assert!(codes(&evidence).is_empty(), "{:?}", codes(&evidence));
    gh.run["conclusion"] = json!("failure");
    let evidence = fixture(&mut gh).unwrap();
    assert!(codes(&evidence).contains(&"ci_unbound"));
}

#[test]
fn refuses_head_drift_and_conflicting_job_identities() {
    let mut gh = Forge::new();
    gh.moved = true;
    assert!(fixture(&mut gh).unwrap_err().contains("drift"));
    let mut gh = Forge::new();
    let mut duplicate = gh.jobs[0].clone();
    duplicate["name"] = json!("different");
    gh.jobs.push(duplicate);
    assert!(fixture(&mut gh).unwrap_err().contains("job identity"));
}

#[test]
fn preserves_failed_and_pending_jobs() {
    let mut gh = Forge::new();
    gh.jobs[0]["conclusion"] = json!("failure");
    gh.jobs[1]["conclusion"] = Value::Null;
    let e = fixture(&mut gh).unwrap();
    assert_eq!(e.ci.jobs[0].conclusion.as_deref(), Some("failure"));
    assert_eq!(e.ci.jobs[1].conclusion, None);
    assert!(codes(&e).contains(&"job_not_green"));
}

#[test]
fn rejects_run_substitution_and_requires_trusted_tree_status() {
    let mut gh = Forge::new();
    gh.statuses[0]["creator"]["id"] = json!(12);
    assert!(codes(&fixture(&mut gh).unwrap()).contains(&"ci_unbound"));

    gh.run["pull_requests"] = json!([{"number": 8}]);
    assert!(fixture(&mut gh).unwrap_err().contains("identity drift"));
}

#[test]
fn replays_archived_ci_attempts() {
    for (snapshot, red) in [
        (include_str!("fixtures/go-ci-45581988751.json"), 0),
        (include_str!("fixtures/go-ci-45588099867.json"), 4),
        (include_str!("fixtures/go-ci-45591011901.json"), 0),
    ] {
        let row: Value = serde_json::from_str(snapshot).unwrap();
        let mut gh = Forge::new();
        gh.pr = row["pr"].as_u64().unwrap();
        gh.run["id"] = row["run"].clone();
        gh.run["head_sha"] = row["head"].clone();
        gh.run["run_attempt"] = row["attempt"].clone();
        gh.run["path"] = row["path"].clone();
        gh.run["event"] = row["event"].clone();
        gh.jobs = row["jobs"].as_array().unwrap().clone();
        for job in &mut gh.jobs {
            job["head_sha"] = row["head"].clone();
            job["run_id"] = row["run"].clone();
            job["run_attempt"] = row["attempt"].clone();
        }
        gh.statuses = row["statuses"].as_array().unwrap().clone();
        let mut e = green();
        e.replay.train_sha = row["head"].as_str().unwrap().into();
        e.tree = row["tree"].as_str().unwrap().into();
        e.ci.workflow_sha256 = row["workflow_sha256"].as_str().unwrap().into();
        e.ci.run_id = row["run"].as_u64().unwrap();
        e.ci.attempt = row["attempt"].as_u64().unwrap().try_into().unwrap();
        // These archived sources contain CI observations, without a current admission or main answer.
        e.delta = None;
        e.approvals.clear();
        e.main = State::Pending;
        let observed = from_forge(&mut gh, e.clone(), 41_898_282).unwrap();
        assert_eq!(observed.head, e.replay.train_sha);
        assert_eq!(observed.ci.run_id, e.ci.run_id);
        assert_eq!(observed.ci.jobs.len(), 17);
        assert_eq!(observed.ci.tier, "hosted");
        assert_eq!(observed.ci.tree == e.tree, red == 0);
        assert_eq!(
            observed
                .ci
                .jobs
                .iter()
                .filter(|j| j.conclusion.as_deref() == Some("failure"))
                .count(),
            red
        );
        gh.jobs.extend(gh.jobs.clone());
        assert_eq!(from_forge(&mut gh, e, 41_898_282).unwrap(), observed);
    }
}

#[test]
fn approvals_stay_bound_to_the_project_pr_head_and_decision() {
    let aliases = Default::default();
    let e = green();
    let head = &e.head;
    let row = format!(
        "| D-100 | name | (09:3xZ, date -u) GO #9 at GO-HEAD {head}; MIGRATION 28 | fixture |"
    );
    let wrong_project = row.replace("| name |", "| other |");
    let wrong_pr = row.replace("GO #9", "GO #10");
    let same = format!("{wrong_project}\n{wrong_pr}\n{row}\n{row}");
    let found = super::super::go_collect_cli::approvals(&same, &e.observed, &aliases).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].migration, Some(28));
    let numbered = row.replace("GO #9", "RULINGS: (1) HOLD #8 (2) GO #9");
    assert_eq!(
        super::super::go_collect_cli::approvals(&numbered, &e.observed, &aliases).unwrap(),
        found
    );
    let ambiguous = numbered.replace("HOLD #8", "GO #8");
    assert!(
        super::super::go_collect_cli::approvals(&ambiguous, &e.observed, &aliases)
            .unwrap()
            .is_empty()
    );
    let conflict = format!("{row}\n{}", row.replace("MIGRATION 28", "MIGRATION 29"));
    assert!(super::super::go_collect_cli::approvals(&conflict, &e.observed, &aliases).is_err());
}

/// Preserve historical GO provenance without approving a different live head.
#[cfg(unix)]
#[test]
fn approvals_resolve_a_historical_go_head() {
    use crate::keeper_commit_map::Aliases;

    let mut e = green();
    let old = "a".repeat(40);
    let removed = "b".repeat(40);
    let zero = "0".repeat(40);
    assert_ne!(old, e.observed.pr_head);
    let aliases = Aliases::from_pairs([(&old, &e.observed.pr_head), (&removed, &zero)]).unwrap();
    let rows = format!(
        "| D-100 | name | GO #9 GO-HEAD {old}; MIGRATION 28 |\n\
         | D-101 | other | GO #9 GO-HEAD {old}; MIGRATION 28 |\n\
         | D-102 | name | GO #10 GO-HEAD {old}; MIGRATION 28 |\n\
         | D-103 | name | GO #9 GO-HEAD {removed}; MIGRATION 28 |"
    );
    let approvals = super::super::go_collect_cli::approvals(&rows, &e.observed, &aliases).unwrap();
    assert_eq!(approvals.len(), 1);
    assert_eq!(approvals[0].d_id, "D-100");
    assert_eq!(approvals[0].migration, Some(28));
    e.keeper_schema.head = 28;
    e.approvals = approvals;
    assert_eq!(codes(&e), ["approval_missing", "migration_missing"]);
    assert_eq!(e.approvals[0].head, old);

    let current = format!("| D-104 | name | GO #9 GO-HEAD {}; MIGRATION 28 |", e.head);
    e.approvals = super::super::go_collect_cli::approvals(&current, &e.observed, &aliases).unwrap();
    assert!(codes(&e).is_empty());
}

/// A historical commit mapping can carry a manual GO but cannot rebind a computed proof.
#[cfg(unix)]
#[test]
fn computed_go_requires_the_literal_observed_head() {
    let e = green();
    let old = "a".repeat(40);
    let aliases = crate::keeper_commit_map::Aliases::from_pairs([(&old, &e.head)]).unwrap();
    let manifest = "f".repeat(64);
    let row = |head: &str| {
        format!(
            "| D-100 | name | GO #9 GO-HEAD {head} GO-REPOSITORY {} GO-BASE {} GO-TREE {} GO-MANIFEST {manifest} CI-RUN 5 CI-ATTEMPT 2 |",
            e.repo, e.base, e.tree,
        )
    };
    assert!(
        super::super::go_collect_cli::approvals(&row(&old), &e.observed, &aliases)
            .unwrap()
            .is_empty()
    );
    let found =
        super::super::go_collect_cli::approvals(&row(&e.head), &e.observed, &aliases).unwrap();
    assert_eq!(found.len(), 1);
    assert!(found[0].computed.is_some());
}
