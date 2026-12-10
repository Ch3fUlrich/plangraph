use super::build_tests::{g, Fx};
use super::deploy::{Blocker, DeployPlan, Target};
use super::deploy_apply::run_cli;
use super::deploy_post::{apply, PostState};
use super::deploy_post_tests::{gate, host_of, oneshot_ok, target, Rows};
use std::collections::BTreeMap;

fn refused_timer() -> Blocker {
    Blocker {
        key: "demo:BLOCK".into(),
        family: "worker.timer".into(),
        host: Some("worker".into()),
        parts: vec![1],
        reasons: vec!["timer is unavailable".into()],
    }
}

fn service_plan() -> DeployPlan {
    DeployPlan {
        targets: vec![Target {
            family: "worker.service".into(),
            host: "worker".into(),
            parts: vec![1],
            items: Default::default(),
        }],
        blockers: vec![refused_timer()],
        skipped: Default::default(),
        keeper_migration: None,
    }
}

fn flags(fx: &Fx, plan: &DeployPlan) -> BTreeMap<String, String> {
    let repo = fx.path();
    let plan_file = repo.join("deploy-plan.json");
    std::fs::write(&plan_file, serde_json::to_vec(plan).unwrap()).unwrap();
    BTreeMap::from([
        ("repo".into(), repo.display().to_string()),
        ("plan".into(), plan_file.display().to_string()),
        ("landed-head".into(), g(repo, &["rev-parse", "HEAD"])),
        (
            "state".into(),
            repo.join("deploy-state.json").display().to_string(),
        ),
    ])
}

#[test]
fn public_dry_run_refuses_unreadable_landed_inputs() {
    let fx = Fx::new();
    let repo = fx.path();
    let plan = service_plan();
    let current = flags(&fx, &plan);
    let error = run_cli(&current).unwrap_err();
    assert!(error.contains("deploy/systemd/worker.service"), "{error}");
    assert!(!repo.join("deploy-state.json").exists());

    std::fs::create_dir_all(repo.join("deploy")).unwrap();
    std::fs::write(
        repo.join("deploy/manifest.toml"),
        "this is not manifest TOML [",
    )
    .unwrap();
    g(repo, &["add", "deploy/manifest.toml"]);
    g(repo, &["commit", "-qm", "landed malformed manifest"]);
    let error = run_cli(&flags(&fx, &plan)).unwrap_err();
    assert!(error.contains("deploy/manifest.toml"), "{error}");
    assert!(!repo.join("deploy-state.json").exists());
}

#[test]
fn public_dry_run_resolves_the_deployed_manifest_entry_in_a_nondefault_dir() {
    let fx = Fx::new();
    let repo = fx.path();
    for (folder, kind) in [("systemd", "simple"), ("worker", "oneshot")] {
        let dir = repo.join("deploy").join(folder);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("worker.service"),
            format!("[Service]\nType={kind}\n"),
        )
        .unwrap();
    }
    std::fs::write(
        repo.join("deploy/manifest.toml"),
        r#"
[[unit]]
name = "old-worker"
files = ["worker.service"]
not_deployed = "old alias"
[[unit]]
name = "worker"
dir = "worker"
files = ["worker.service"]
hosts = ["all"]
first_run = "starts"
"#,
    )
    .unwrap();
    g(repo, &["add", "deploy"]);
    g(
        repo,
        &["commit", "-qm", "landed worker outside default directory"],
    );
    let lines = run_cli(&flags(&fx, &service_plan())).unwrap().join("\n");
    assert!(
        lines.contains("blocked worker.service@worker: paired timer worker.timer"),
        "{lines}"
    );
}

#[test]
fn public_dry_run_blocks_a_landed_oneshot_before_install() {
    let fx = Fx::new();
    let repo = fx.path();
    let unit = repo.join("deploy/systemd/worker.service");
    std::fs::create_dir_all(unit.parent().unwrap()).unwrap();
    std::fs::write(
        &unit,
        "[Unit]\nDescription=Worker\n[Service]\nType = oneshot\n",
    )
    .unwrap();
    g(repo, &["add", "deploy/systemd/worker.service"]);
    g(repo, &["commit", "-qm", "landed oneshot"]);
    // The deploy command examines the pinned landing, even if the checkout now differs.
    std::fs::write(unit, "[Service]\nType=simple\n").unwrap();
    let plan = service_plan();
    let first = flags(&fx, &plan);
    let lines = run_cli(&first).unwrap().join("\n");
    assert!(
        lines.contains("blocked worker.service@worker: paired timer worker.timer"),
        "{lines}"
    );
    assert!(!lines.contains("would install worker.service"), "{lines}");
    assert!(!repo.join("deploy-state.json").exists());

    // A same-name refusal on a different host cannot block this service.
    let mut other_host = plan;
    other_host.blockers[0].host = Some("other-worker".into());
    let lines = run_cli(&flags(&fx, &other_host)).unwrap().join("\n");
    assert!(
        lines.contains("would install worker.service@worker"),
        "{lines}"
    );
}

#[test]
fn an_existing_oneshot_with_a_refused_timer_is_read_but_never_installed() {
    let mut host = host_of(&[("worker.service", oneshot_ok())]);
    host.before.insert("worker.service".into(), oneshot_ok());
    let rows = Rows::default();
    let mut state = PostState::default();
    let report = apply(
        &[target("worker.service", "worker", &["demo:WORKER"])],
        &gate_with_refused_timer(),
        &host,
        &rows,
        &mut state,
        &mut |_| Ok(()),
    )
    .unwrap();
    assert!(report
        .lines()
        .join("\n")
        .contains("blocked worker.service@worker: paired timer worker.timer"));
    assert_eq!(host.calls.into_inner(), ["read worker.service@worker"]);
    assert!(rows.0.into_inner().is_empty());
    assert!(state.done.is_empty() && state.failed.is_none());
}

#[test]
fn a_new_landed_oneshot_with_a_refused_timer_never_reaches_the_host() {
    // The fake host reports ABSENT before installation of this unit.
    let host = host_of(&[("worker.service", oneshot_ok())]);
    let rows = Rows::default();
    let mut state = PostState::default();
    let mut gate = gate_with_refused_timer();
    gate.landed_oneshots.insert("worker.service".into());
    let report = apply(
        &[target("worker.service", "worker", &["demo:WORKER"])],
        &gate,
        &host,
        &rows,
        &mut state,
        &mut |_| Ok(()),
    )
    .unwrap();
    assert_eq!(report.blocked.len(), 1);
    assert_eq!(report.blocked[0].0, "worker.service@worker");
    assert!(host.calls.into_inner().is_empty());
    assert!(rows.0.into_inner().is_empty());
    assert!(state.done.is_empty() && state.failed.is_none());
}

fn gate_with_refused_timer() -> super::deploy_run::Gate {
    let mut gate = gate();
    gate.refused_timers
        .insert(("worker".into(), "worker.timer".into()));
    gate
}
