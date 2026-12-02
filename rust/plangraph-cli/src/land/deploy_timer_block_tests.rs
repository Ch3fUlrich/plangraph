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
    let rev = g(repo, &["rev-parse", "HEAD"]);
    // The deploy command examines the pinned landing, even if the checkout now differs.
    std::fs::write(unit, "[Service]\nType=simple\n").unwrap();
    let plan = DeployPlan {
        targets: vec![Target {
            family: "worker.service".into(),
            host: "worker".into(),
            parts: vec![1],
            items: Default::default(),
        }],
        blockers: vec![refused_timer()],
        skipped: Default::default(),
    };
    let plan_file = repo.join("deploy-plan.json");
    std::fs::write(&plan_file, serde_json::to_vec(&plan).unwrap()).unwrap();
    let state = repo.join("deploy-state.json");
    let flags = BTreeMap::from([
        ("repo".into(), repo.display().to_string()),
        ("plan".into(), plan_file.display().to_string()),
        ("landed-head".into(), rev),
        ("state".into(), state.display().to_string()),
    ]);
    let lines = run_cli(&flags).unwrap().join("\n");
    assert!(
        lines.contains("blocked worker.service@worker: paired timer worker.timer"),
        "{lines}"
    );
    assert!(!lines.contains("would install worker.service"), "{lines}");
    assert!(!state.exists());

    // A same-name refusal on a different host cannot block this service.
    let mut other_host = plan;
    other_host.blockers[0].host = Some("other-worker".into());
    std::fs::write(&plan_file, serde_json::to_vec(&other_host).unwrap()).unwrap();
    let lines = run_cli(&flags).unwrap().join("\n");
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

fn gate_with_refused_timer() -> super::deploy_run::Gate {
    let mut gate = gate();
    gate.refused_timers
        .insert(("worker".into(), "worker.timer".into()));
    gate
}
