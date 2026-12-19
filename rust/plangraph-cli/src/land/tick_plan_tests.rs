use super::*;
use crate::land::main_state::State;

/// Configure a fixture that previews train selection without publishing.
fn shadow_config(root: &Path) -> Config {
    Config {
        computed_go_request: None,
        mode: Mode::Shadow,
        parts: root.join("ready.json"),
        accept_dir: root.join("answers"),
        single_seat: None,
        out: root.join("trains"),
        grant_digest: "fixture".into(),
        snapshot_position: 1,
        attributes: String::new(),
        protected: Vec::new(),
    }
}

/// An all-dropped recovery plan can be previewed without retiring its source or saving pace.
#[test]
fn shadow_does_not_settle_a_saved_empty_recovery() {
    let home = tempfile::tempdir().unwrap();
    let base = "a".repeat(40);
    let root = home.path();
    let journal = root.join("pending.json");
    let source = Pull {
        number: 1,
        branch: "land/train-fixture".into(),
        head: "b".repeat(40),
    };
    let mut plan = Plan::new(&base, Vec::new(), vec![source], None).unwrap();
    plan.recovery = Some(Recovery {
        run: 4,
        attempt: 1,
        tests: ["fixture".into()].into(),
        dropped: Vec::new(),
    });
    save_plan(&journal, &plan).unwrap();
    let before = std::fs::read(&journal).unwrap();
    let config = shadow_config(root);
    let accept = AcceptGate::new(config.accept_dir.clone(), accept::DEFAULT_SINGLE_SEAT);
    let main = Answer {
        tip: base,
        state: State::Green,
        runs: Vec::new(),
        bound_t: 0,
        at: 4000,
    };
    let mut forge = super::super::tests::FakeForge::default();
    let rows = finish_plan(
        root,
        &config,
        &journal,
        &main,
        &mut forge,
        accept,
        plan,
        &[],
        false,
    )
    .unwrap();
    assert!(rows[0].contains(r#""tick":"close""#));
    assert!(forge.closed.is_empty());
    assert!(!root.join("train-pace.json").exists());
    assert_eq!(std::fs::read(&journal).unwrap(), before);
}

/// A saved recovery tied to an obsolete base releases the journal without replaying it.
#[test]
fn pending_recovery_clears_after_main_advances() {
    let fixture = tempfile::tempdir().unwrap();
    let journal = fixture.path().join("pending.json");
    let base = "a".repeat(40);
    let source = Pull {
        number: 1,
        branch: "land/train-fixture".into(),
        head: "c".repeat(40),
    };
    let mut plan = Plan::new(&base, Vec::new(), vec![source.clone()], None).unwrap();
    let mut forge = super::super::tests::FakeForge::default();
    forge.closed.push((source.number, 2));
    plan.recovery = Some(Recovery {
        run: 1,
        attempt: 1,
        tests: Default::default(),
        dropped: Vec::new(),
    });
    save_plan(&journal, &plan).unwrap();
    assert!(
        cancel_stale_recovery_base(&journal, &plan, &base, &mut forge)
            .unwrap()
            .is_none()
    );
    let status = cancel_stale_recovery_base(&journal, &plan, &"b".repeat(40), &mut forge)
        .unwrap()
        .unwrap();
    assert!(status[0].contains("recovery_base_changed"));
    assert!(!journal.exists());
    let pace = train_pace::Pace::read(&journal.with_file_name("train-pace.json")).unwrap();
    assert!(pace.recovered(&source.head));
}

/// Shadow may exercise writer-only admissions and beta still requires a counted review.
#[test]
fn writer_checks_only_parts_reach_shadow_without_entering_beta() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let config = shadow_config(root);
    std::fs::create_dir(&config.accept_dir).unwrap();
    let base = "a".repeat(40);
    let head = "b".repeat(40);
    let mut part = crate::land::build_tests::part(1, &head, None);
    part.own_base = Some(base.clone());
    part.receipt.writer_run_id = Some(part.receipt.run_id.clone());
    let mut batches = crate::land::own_replay::NativeBatches::default();
    batches.accepted.insert(
        head,
        crate::land::own_replay::NativeBatch {
            base: base.clone(),
            writer: Some(part.receipt.run_id.clone()),
            seats: Default::default(),
            checked_at: Some(3000),
        },
    );
    let gate = AcceptGate::new(config.accept_dir.clone(), accept::DEFAULT_SINGLE_SEAT)
        .with_native_batches(&batches);
    let main = Answer {
        tip: base.clone(),
        state: State::Green,
        runs: Vec::new(),
        bound_t: 0,
        at: 4000,
    };
    let mut forge = super::super::tests::FakeForge::default();
    let plan = || Plan::new(&base, vec![part.clone()], Vec::new(), Some(2)).unwrap();
    let run = |forge: &mut super::super::tests::FakeForge, beta| {
        finish_plan(
            root,
            &config,
            &root.join("pending.json"),
            &main,
            forge,
            gate.clone(),
            plan(),
            &[],
            beta,
        )
    };
    assert!(run(&mut forge, false).unwrap()[0].contains(r#""tick":"close""#));
    assert!(run(&mut forge, true)
        .unwrap_err()
        .contains("no counted ACCEPT"));
}
