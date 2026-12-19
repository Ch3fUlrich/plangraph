use super::build_tests::{g, Fx};
use super::deploy::{DeployPlan, Target};
use super::deploy_apply::run_cli;
use super::deploy_approval::verify_bound_go;
use super::deploy_train::step_flags;
use super::go_verify::{
    verify, Approval, Ci, DeltaAcceptance, Evidence, GoJob, KeeperSchema, Observed, Pins, Replay,
    EVENT, WORKFLOW_PATH,
};
use super::main_state::State;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

fn valid_evidence(head: &str, tree: &str) -> Evidence {
    let pins = Pins::protected().unwrap();
    let jobs = pins.matrix.tiers["self"]
        .keys()
        .map(|name| GoJob {
            name: name.clone(),
            conclusion: Some("success".into()),
            attempt: 1,
        })
        .collect();
    let e = Evidence {
        repo: "fleet/plangraph".into(),
        pr: 42,
        base: "0".repeat(40),
        head: head.to_owned(),
        tree: tree.to_owned(),
        manifest: "m1".into(),
        observed: Observed {
            repo: "fleet/plangraph".into(),
            pr: 42,
            pr_head: head.to_owned(),
            pr_base: "0".repeat(40),
            main_tip: "0".repeat(40),
        },
        replay: Replay {
            main_in: None,
            verified: true,
            base: "0".repeat(40),
            train_sha: head.to_owned(),
            manifest: "m1".into(),
        },
        ci: Ci {
            repo: "fleet/plangraph".into(),
            workflow: WORKFLOW_PATH.into(),
            workflow_sha256: pins.workflow_sha256.clone(),
            event: EVENT.into(),
            run_id: 99,
            attempt: 1,
            latest_attempt: 1,
            head: head.to_owned(),
            tree: tree.to_owned(),
            tier: "self".into(),
            jobs,
        },
        approvals: vec![Approval {
            d_id: "D-777".into(),
            repo: "fleet/plangraph".into(),
            pr: 42,
            head: head.to_owned(),
            migration: None,
            computed: None,
        }],
        delta: Some(DeltaAcceptance {
            run_id: format!("run-{}", "ab".repeat(16)),
            head: head.to_owned(),
            manifest: "m1".into(),
            accepted: true,
        }),
        changed_paths: vec!["rust/plangraph-cli/src/lib.rs".into()],
        grants: vec![],
        main: State::Green,
        keeper_schema: KeeperSchema { base: 27, head: 27 },
    };
    assert_eq!(verify(&e, &pins), Vec::new());
    e
}

fn sample_plan() -> DeployPlan {
    DeployPlan {
        targets: vec![Target {
            family: "pg-x.service".into(),
            host: "alpha".into(),
            parts: vec![42],
            items: BTreeSet::from(["demo:UNIT".to_owned()]),
        }],
        ..Default::default()
    }
}

fn repo_fixture() -> (Fx, String, String) {
    let fx = Fx::new();
    std::fs::write(fx.path().join("README.md"), "seed\n").unwrap();
    g(fx.path(), &["add", "-A"]);
    g(fx.path(), &["commit", "-qm", "seed"]);
    let head = g(fx.path(), &["rev-parse", "HEAD"]);
    g(
        fx.path(),
        &["update-ref", "refs/remotes/origin/main", &head],
    );
    let tree = g(fx.path(), &["rev-parse", "HEAD^{tree}"]);
    (fx, head, tree)
}

#[test]
fn fixround_protected_deploy_requires_a_landing_reachable_from_main() {
    let (fx, base, _) = repo_fixture();
    let repo = fx.path();
    let head = fx.commit(&base, "train.txt", "train\n");
    let main = fx.commit(&head, "later.txt", "later\n");
    let tree = g(repo, &["rev-parse", &format!("{head}^{{tree}}")]);
    let plan = sample_plan();
    let evidence = valid_evidence(&head, &tree);
    let mut doc = serde_json::to_value(evidence).unwrap();
    doc["deploy"] = json!({
        "plan_sha256": plan.sha256().unwrap(),
        "targets": ["pg-x.service@alpha"]
    });
    let path = repo.join("go.json");
    std::fs::write(&path, serde_json::to_vec(&doc).unwrap()).unwrap();
    let flags = BTreeMap::from([("go-evidence".into(), path.display().to_string())]);
    let verify = || verify_bound_go(&plan, &plan.run_targets(), repo, &head, &flags);
    assert!(verify().unwrap_err().contains("origin/main"));
    g(repo, &["update-ref", "refs/remotes/origin/main", &main]);
    verify().unwrap();
}

#[test]
fn apply_refuses_valid_go_evidence_without_bound_deploy_plan() {
    let (fx, head, tree) = repo_fixture();
    let plan = sample_plan();
    let ev = valid_evidence(&head, &tree);
    let ev_path = fx.path().join("go.json");
    std::fs::write(&ev_path, serde_json::to_vec(&ev).unwrap()).unwrap();
    let flags = BTreeMap::from([("go-evidence".into(), ev_path.display().to_string())]);
    let err = verify_bound_go(&plan, &plan.run_targets(), fx.path(), &head, &flags).unwrap_err();
    assert!(err.contains("protected GO approval"), "{err}");
    assert!(err.contains("deploy"), "{err}");
}

#[test]
fn apply_refuses_edited_plan_or_targets_even_when_cli_flags_match_edited_plan() {
    let (fx, head, tree) = repo_fixture();
    let approved = sample_plan();
    let approved_sha = approved.sha256().unwrap();
    let mut edited = approved.clone();
    edited.targets[0].host = "beta".into();
    let edited_sha = edited.sha256().unwrap();

    let ev = valid_evidence(&head, &tree);
    let mut doc = serde_json::to_value(&ev).unwrap();
    doc["deploy"] = json!({
        "plan_sha256": approved_sha,
        "targets": ["pg-x.service@alpha"]
    });
    let ev_path = fx.path().join("go.json");
    let plan_path = fx.path().join("plan.json");
    let state_path = fx.path().join("state.json");
    std::fs::write(&ev_path, serde_json::to_vec(&doc).unwrap()).unwrap();
    std::fs::write(&plan_path, serde_json::to_vec(&edited).unwrap()).unwrap();

    let flags = BTreeMap::from([
        ("plan".into(), plan_path.display().to_string()),
        ("state".into(), state_path.display().to_string()),
        ("repo".into(), fx.path().display().to_string()),
        ("landed-head".into(), head.clone()),
        ("mode".into(), "apply".into()),
        ("go-evidence".into(), ev_path.display().to_string()),
        ("plan-sha256".into(), edited_sha),
        ("approved-targets".into(), "pg-x.service@beta".into()),
    ]);
    let err = run_cli(&flags).unwrap_err();
    assert!(err.contains("protected GO approval"), "{err}");
    assert!(!state_path.exists());
}

#[test]
fn apply_refuses_tampered_target_list_even_when_digest_matches() {
    let (fx, head, tree) = repo_fixture();
    let plan = sample_plan();
    let ev = valid_evidence(&head, &tree);
    let mut doc = serde_json::to_value(&ev).unwrap();
    doc["deploy_plan_sha256"] = json!(plan.sha256().unwrap());
    doc["deploy_targets"] = json!(["pg-x.service@other"]);
    let ev_path = fx.path().join("go.json");
    std::fs::write(&ev_path, serde_json::to_vec(&doc).unwrap()).unwrap();
    let flags = BTreeMap::from([("go-evidence".into(), ev_path.display().to_string())]);
    let err = verify_bound_go(&plan, &plan.run_targets(), fx.path(), &head, &flags).unwrap_err();
    assert!(err.contains("protected GO approval"), "{err}");
}

#[test]
fn apply_refuses_failing_go_verify_or_unlanded_evidence_head() {
    let (fx, head, tree) = repo_fixture();
    let plan = sample_plan();
    let mut ev = valid_evidence(&head, &tree);
    ev.ci.jobs[0].conclusion = Some("failure".into());
    let mut doc = serde_json::to_value(&ev).unwrap();
    doc["deploy"] = json!({
        "plan_sha256": plan.sha256().unwrap(),
        "targets": ["pg-x.service@alpha"]
    });
    let ev_path = fx.path().join("go-bad-ci.json");
    std::fs::write(&ev_path, serde_json::to_vec(&doc).unwrap()).unwrap();
    let flags = BTreeMap::from([("go-evidence".into(), ev_path.display().to_string())]);
    let err = verify_bound_go(&plan, &plan.run_targets(), fx.path(), &head, &flags).unwrap_err();
    assert!(err.contains("protected GO approval"), "{err}");

    let ev_other = valid_evidence(&"1".repeat(40), &tree);
    let mut doc2 = serde_json::to_value(&ev_other).unwrap();
    doc2["deploy"] = json!({
        "plan_sha256": plan.sha256().unwrap(),
        "targets": ["pg-x.service@alpha"]
    });
    let ev2_path = fx.path().join("go-unlanded.json");
    std::fs::write(&ev2_path, serde_json::to_vec(&doc2).unwrap()).unwrap();
    let flags2 = BTreeMap::from([("go-evidence".into(), ev2_path.display().to_string())]);
    let err2 = verify_bound_go(&plan, &plan.run_targets(), fx.path(), &head, &flags2).unwrap_err();
    assert!(err2.contains("protected GO approval"), "{err2}");
}

#[test]
fn apply_admits_bound_protected_go_and_train_forwards_go_evidence_and_row_cmd() {
    let (fx, head, tree) = repo_fixture();
    let one_target = sample_plan();
    let ev_target = valid_evidence(&head, &tree);
    let mut doc_target = serde_json::to_value(&ev_target).unwrap();
    doc_target["deploy"] = json!({
        "plan_sha256": one_target.sha256().unwrap(),
        "targets": ["pg-x.service@alpha"]
    });
    let ev_target_path = fx.path().join("go-target.json");
    std::fs::write(&ev_target_path, serde_json::to_vec(&doc_target).unwrap()).unwrap();
    verify_bound_go(
        &one_target,
        &one_target.run_targets(),
        fx.path(),
        &head,
        &BTreeMap::from([("go-evidence".into(), ev_target_path.display().to_string())]),
    )
    .unwrap();

    let plan = DeployPlan::default();
    let ev = valid_evidence(&head, &tree);
    let mut doc = serde_json::to_value(&ev).unwrap();
    doc["deploy"] = json!({
        "plan_sha256": plan.sha256().unwrap(),
        "targets": []
    });
    let ev_path = fx.path().join("go-ok.json");
    let plan_path = fx.path().join("plan.json");
    let state_path = fx.path().join("state.json");
    let hosts_path = fx.path().join("hosts.json");
    let reg = include_str!("../../../../docs/schemas/examples/hosts.example.json");
    std::fs::write(&ev_path, serde_json::to_vec(&doc).unwrap()).unwrap();
    std::fs::write(&plan_path, serde_json::to_vec(&plan).unwrap()).unwrap();
    std::fs::write(&hosts_path, reg).unwrap();

    let flags = BTreeMap::from(
        [
            ("plan", plan_path.display().to_string()),
            ("state", state_path.display().to_string()),
            ("repo", fx.path().display().to_string()),
            ("landed-head", head.clone()),
            ("hosts", hosts_path.display().to_string()),
            ("row-cmd", "true".to_owned()),
            ("mode", "apply".to_owned()),
            ("go-evidence", ev_path.display().to_string()),
        ]
        .map(|(k, v)| (k.to_owned(), v)),
    );
    assert!(run_cli(&flags).is_ok());

    let train_flags = BTreeMap::from(
        [
            ("repo", fx.path().display().to_string()),
            ("base", head.clone()),
            ("merge", head.clone()),
            ("train-head", head),
            ("state-dir", fx.path().join("train").display().to_string()),
        ]
        .map(|(k, v)| (k.to_owned(), v)),
    );
    let env_map = BTreeMap::from([
        ("PG_LAND_DEPLOY_GO_EVIDENCE", ev_path.display().to_string()),
        ("PG_LAND_KEEPER_L1", "plangraph keeper --as l1".to_owned()),
    ]);
    let (_, run_map) = step_flags(&train_flags, true, &|k| env_map.get(k).cloned()).unwrap();
    assert_eq!(
        run_map.get("go-evidence"),
        Some(&ev_path.display().to_string())
    );
    assert_eq!(
        run_map.get("row-cmd").map(String::as_str),
        Some("plangraph keeper --as l1 evidence {key} --kind deploy --ref {ref}")
    );
}

#[test]
fn deploy_accepts_a_landed_remerge_bound_to_the_observed_main() {
    let fx = Fx::new();
    let repo = fx.path();
    let base = fx.base();
    let part = fx.commit(&base, "part.txt", "part\n");
    let main = fx.commit(&base, "landed.txt", "landed\n");
    g(repo, &["checkout", "--detach", &part]);
    g(repo, &["merge", "--no-ff", "-m", "Merge new main", &main]);
    let head = g(repo, &["rev-parse", "HEAD"]);
    g(repo, &["checkout", "--detach", &main]);
    g(
        repo,
        &["merge", "--no-ff", "-m", "Land second train", &head],
    );
    let landed = g(repo, &["rev-parse", "HEAD"]);
    g(repo, &["update-ref", "refs/remotes/origin/main", &main]);
    let tree = g(repo, &["rev-parse", "HEAD^{tree}"]);
    let mut evidence = valid_evidence(&head, &tree);
    evidence.base = base.clone();
    evidence.replay.base = base;
    evidence.replay.main_in = Some(main.clone());
    evidence.observed.main_tip = main.clone();
    evidence.observed.pr_base = main;
    let plan = sample_plan();
    let mut doc = serde_json::to_value(&evidence).unwrap();
    doc["deploy"] = json!({
        "plan_sha256": plan.sha256().unwrap(),
        "targets": ["pg-x.service@alpha"]
    });
    let path = repo.join("go.json");
    std::fs::write(&path, serde_json::to_vec(&doc).unwrap()).unwrap();
    let flags = BTreeMap::from([("go-evidence".into(), path.display().to_string())]);
    let verify = || verify_bound_go(&plan, &plan.run_targets(), repo, &landed, &flags);
    assert!(verify().unwrap_err().contains("origin/main"));
    g(repo, &["update-ref", "refs/remotes/origin/main", &landed]);
    verify().unwrap();
}
