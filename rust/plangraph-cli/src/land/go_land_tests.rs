use super::go_land::{step, Mode};
use super::go_verify::Computed;
use super::go_verify_tests::{green, pins};

/// A legacy GO and a computed GO for another test attempt cannot authorize a landing.
#[test]
fn scheduled_landing_requires_the_computed_go_for_the_exact_tested_candidate() {
    let mut evidence = green();
    let pins = pins();
    let mut land = |_: &_| panic!("a refused train reached the merge operation");
    assert!(step(&evidence, &pins, Mode::Apply, 123, &mut land).is_err());

    evidence.approvals[0].computed = Some(Computed {
        base: evidence.base.clone(),
        tree: evidence.tree.clone(),
        manifest: evidence.manifest.clone(),
        run: evidence.ci.run_id,
        attempt: evidence.ci.attempt + 1,
    });
    assert!(step(&evidence, &pins, Mode::Apply, 123, &mut land).is_err());

    evidence.approvals[0].computed.as_mut().unwrap().attempt = evidence.ci.attempt;
    let observed = step(&evidence, &pins, Mode::Shadow, 123, &mut land).unwrap();
    assert_eq!(observed["outcome"], "would_land");
    assert_eq!(observed["head"], evidence.head);
    assert_eq!(observed["tree"], evidence.tree);
    assert_eq!(observed["at"], 123);

    let mut calls = 0;
    let applied = step(&evidence, &pins, Mode::Apply, 124, &mut |candidate| {
        calls += 1;
        assert_eq!(candidate, &evidence);
        Ok(())
    })
    .unwrap();
    assert_eq!(calls, 1);
    assert_eq!(applied["outcome"], "landed");
}

/// A separate exact-head migration authorization is valid alongside a computed GO.
#[test]
fn scheduled_landing_preserves_separate_migration_approval() {
    let mut evidence = green();
    evidence.keeper_schema.head += 1;
    let mut migration = evidence.approvals[0].clone();
    migration.migration = Some(evidence.keeper_schema.head);
    evidence.approvals[0].computed = Some(Computed {
        base: evidence.base.clone(),
        tree: evidence.tree.clone(),
        manifest: evidence.manifest.clone(),
        run: evidence.ci.run_id,
        attempt: evidence.ci.attempt,
    });
    evidence.approvals.push(migration);
    let mut land = |_: &_| Ok(());
    assert!(step(&evidence, &pins(), Mode::Apply, 123, &mut land).is_ok());
    evidence.approvals[0].computed = None;
    assert!(step(&evidence, &pins(), Mode::Apply, 123, &mut land).is_err());
}

/// A pushed batch derives its authority from the exact recorded train part and tree.
#[test]
fn scheduled_landing_binds_the_pushed_batch_and_its_train_part() {
    use super::build_tests::{g, Fx};
    use serde_json::json;

    let fixture = Fx::new();
    let repo = fixture.path();
    let mut evidence = green();
    evidence.observed.main_tip = fixture.base();
    evidence.head = fixture.commit(&evidence.observed.main_tip, "train", "train");
    evidence.tree = g(repo, &["rev-parse", &format!("{}^{{tree}}", evidence.head)]);
    g(
        repo,
        &["merge", "--no-ff", "-m", "Fold the train", &evidence.head],
    );
    let head = g(repo, &["rev-parse", "HEAD"]);
    let mut state = json!({
        "repo": evidence.repo, "base": "main", "base_head": evidence.observed.main_tip,
        "status": "pushed", "pr": 45, "head": head,
        "merged": [{"pr": evidence.pr, "head": evidence.head}],
    });
    let binding = |state: &serde_json::Value| {
        super::go_land::batch_candidate(repo, state, &evidence)
            .map(|(pr, head)| (pr, head.to_owned()))
    };
    assert_ne!(head, evidence.head);
    assert_eq!(binding(&state).unwrap(), (45, head.clone()));
    state["merged"][0]["pr"] = json!(99);
    assert!(binding(&state).is_err());
    state["merged"][0]["pr"] = json!(evidence.pr);
    state["head"] = json!(fixture.commit(&head, "unreviewed", "unreviewed"));
    assert!(binding(&state).is_err());
}
