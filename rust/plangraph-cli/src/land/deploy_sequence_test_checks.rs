use super::*;

#[test]
fn rollout_contract_merge_readback_rechecks_the_tip_even_on_reconciliation() {
    let fixture = Fixture::new();
    let seq = fixture.sequence(REV);
    let mut fake = Fake::default();
    let step = Step::VerifyMerge;
    seed(&seq, &mut fake, step);
    fake.complete
        .insert((step, Host::Controller, Direction::Forward));
    fake.tip_matches_remaining = Some(1);

    for _ in 0..2 {
        assert!(
            matches!(apply(&seq, &mut fake, step), Err(Fault::Refused(reason)) if reason.contains("trusted upstream tip"))
        );
        assert_eq!(seq.status().unwrap().state(step), State::Partial);
        assert!(!fake
            .calls
            .iter()
            .any(|(phase, ..)| matches!(*phase, "read" | "mutate")));
    }
    fake.tip_matches_remaining = None;
    fake.exact_tip = true;
    apply(&seq, &mut fake, step).unwrap();
    assert_eq!(seq.status().unwrap().state(step), State::Done);
}

#[test]
fn rollout_contract_rechecks_the_exact_tip_before_host_sync_starts() {
    let fixture = Fixture::new();
    let seq = fixture.sequence(REV);
    let mut fake = Fake::default();
    let step = Step::SyncOtherHosts;
    seed(&seq, &mut fake, step);

    fake.exact_tip = false;
    assert!(matches!(
        apply(&seq, &mut fake, step),
        Err(Fault::Refused(_))
    ));
    assert_eq!(seq.status().unwrap().state(step), State::Pending);
    assert!(!fake
        .calls
        .iter()
        .any(|(phase, ..)| matches!(*phase, "tree" | "mutate")));

    fake.calls.clear();
    fake.exact_tip = true;
    fake.tip_moves_on_tree = Some(Host::BuildHost);
    assert!(matches!(
        apply(&seq, &mut fake, step),
        Err(Fault::Refused(_))
    ));
    assert_eq!(seq.status().unwrap().state(step), State::Partial);
    assert!(fake.calls.ends_with(&[
        ("tree", step, Host::BuildHost, Direction::Forward),
        ("tip", step, Host::BuildHost, Direction::Forward),
    ]));
    assert!(!fake.calls.iter().any(|(phase, ..)| *phase == "mutate"));
}

#[test]
fn rollout_contract_rechecks_the_controller_tip_before_host_sync() {
    let fixture = Fixture::new();
    let seq = fixture.sequence(REV);
    let mut fake = Fake::default();
    let step = Step::HostSyncController;
    seed(&seq, &mut fake, step);

    fake.tip_matches_remaining = Some(1);
    assert!(matches!(
        apply(&seq, &mut fake, step),
        Err(Fault::Refused(_))
    ));
    assert_eq!(seq.status().unwrap().state(step), State::Partial);
    assert!(fake.calls.ends_with(&[
        ("pre", step, Host::Controller, Direction::Forward),
        ("tip", step, Host::Controller, Direction::Forward),
        ("tip", step, Host::Controller, Direction::Forward),
    ]));
    assert!(!fake
        .calls
        .iter()
        .any(|(phase, ..)| matches!(*phase, "tree" | "mutate")));
}

#[test]
fn rollout_contract_applies_and_rolls_back_all_twelve_steps() {
    use Host::{BuildHost, Controller, Workstation};

    let fixture = Fixture::new();
    let seq = fixture.sequence(REV);
    let mut fake = Fake::default();
    let fleet = &[Controller, BuildHost, Workstation];
    let controller = &[Controller];
    let operations: [(Step, &[Host]); 12] = [
        (Step::HoldTimers, fleet),
        (Step::Backups, fleet),
        (Step::VerifyMerge, controller),
        (Step::FixHostSync, fleet),
        (Step::InstallController, controller),
        (Step::InstallBuildHost, &[BuildHost]),
        (Step::InstallWorkstation, &[Workstation]),
        (Step::MigrateSchema, controller),
        (Step::TreeAndKeeper, controller),
        (Step::SyncOtherHosts, &[BuildHost, Workstation]),
        (Step::HostSyncController, controller),
        (Step::ReleaseTimers, fleet),
    ];

    for direction in [Direction::Forward, Direction::Rollback] {
        let mut order = operations;
        if direction == Direction::Rollback {
            order.reverse();
        }
        for (step, hosts) in order {
            fake.calls.clear();
            let request = if direction == Direction::Forward {
                Request::apply(step)
            } else {
                Request::rollback(step)
            };
            let schema_noop = step == Step::MigrateSchema && direction == Direction::Rollback;
            if step == Step::VerifyMerge {
                fake.complete.insert((step, Controller, direction));
            }

            seq.execute(&mut fake, request).unwrap();
            let hosts_for = |stage| {
                fake.calls
                    .iter()
                    .filter_map(|&(phase, actual_step, host, actual_direction)| {
                        assert_eq!((actual_step, actual_direction), (step, direction));
                        (phase == stage).then_some(host)
                    })
                    .collect::<Vec<_>>()
            };
            let (invariants, state) = if direction == Direction::Forward {
                (fleet.as_slice(), State::Done)
            } else {
                (hosts, State::Pending)
            };
            let inspected = if schema_noop { &[] } else { hosts };
            let mutated = if step == Step::VerifyMerge {
                &[]
            } else {
                inspected
            };
            assert_eq!(hosts_for("invariants"), invariants, "{step:?}");
            assert_eq!(hosts_for("pre"), inspected, "{step:?}");
            assert_eq!(hosts_for("mutate"), mutated, "{step:?}");
            assert_eq!(hosts_for("read"), inspected, "{step:?}");
            assert_eq!(seq.status().unwrap().state(step), state, "{step:?}");
        }
    }
}

#[test]
fn rollout_contract_schema_gate_refuses_downgrade_and_checks_both_restart_directions() {
    let fixture = Fixture::new();
    let seq = fixture.sequence(REV);
    let mut fake = Fake::default();
    seed(&seq, &mut fake, Step::MigrateSchema);
    fake.schema.applied = 29;
    assert!(matches!(
        apply(&seq, &mut fake, Step::MigrateSchema),
        Err(Fault::Refused(_))
    ));
    assert_eq!(
        seq.status().unwrap().state(Step::MigrateSchema),
        State::Pending
    );
    assert!(!fake.calls.iter().any(|(phase, ..)| *phase == "mutate"));

    fake.schema.applied = 28;
    apply(&seq, &mut fake, Step::MigrateSchema).unwrap();
    let restart = |direction| ("mutate", Step::TreeAndKeeper, Host::Controller, direction);
    for direction in [Direction::Forward, Direction::Rollback] {
        fake.calls.clear();
        fake.schema.applied = if direction == Direction::Forward {
            27
        } else {
            28
        };
        fake.schema.constraints_verified = direction == Direction::Forward;
        let mut request = Request::apply(Step::TreeAndKeeper);
        if direction == Direction::Rollback {
            request = Request::rollback(Step::TreeAndKeeper);
        }
        assert!(matches!(
            seq.execute(&mut fake, request),
            Err(Fault::Refused(_))
        ));
        assert!(!fake.calls.contains(&restart(direction)));
        let phases: Vec<_> = fake
            .calls
            .iter()
            .filter(|(_, step, _, _)| *step == Step::TreeAndKeeper)
            .map(|(phase, ..)| *phase)
            .collect();
        assert!(phases.ends_with(&["tree", "schema"]), "{phases:?}");
    }
    fake.schema.constraints_verified = true;
    fake.calls.clear();
    seq.execute(&mut fake, Request::rollback(Step::TreeAndKeeper))
        .unwrap();
    assert!(fake.calls.contains(&restart(Direction::Rollback)));
    assert_eq!(
        seq.status().unwrap().state(Step::TreeAndKeeper),
        State::Pending
    );
    fake.calls.clear();
    seq.execute(&mut fake, Request::rollback(Step::MigrateSchema))
        .unwrap();
    assert!(!fake.calls.iter().any(|(phase, ..)| *phase == "mutate"));
}

#[test]
fn rollout_contract_migration_readback_blocks_the_keeper_until_schema_is_proven() {
    for (applied, constraints_verified) in [(27, true), (28, false)] {
        let fixture = Fixture::new();
        let seq = fixture.sequence(REV);
        let mut fake = Fake::default();
        let step = Step::MigrateSchema;
        seed(&seq, &mut fake, step);
        fake.schema.applied = applied;
        fake.schema.constraints_verified = constraints_verified;

        assert!(matches!(
            apply(&seq, &mut fake, step),
            Err(Fault::Failed(reason)) if reason == "readback incomplete for Controller"
        ));
        assert_eq!(seq.status().unwrap().state(step), State::Partial);
        fake.calls.clear();
        assert!(matches!(
            apply(&seq, &mut fake, Step::TreeAndKeeper),
            Err(Fault::Refused(reason)) if reason.contains("MigrateSchema")
        ));
        assert!(fake.calls.is_empty());

        fake.schema.applied = fake.schema.required;
        fake.schema.constraints_verified = true;
        apply(&seq, &mut fake, step).unwrap();
        assert!(!fake.calls.iter().any(|(phase, ..)| *phase == "mutate"));
        assert_eq!(seq.status().unwrap().state(step), State::Done);
    }
}

#[test]
fn rollout_contract_checks_memory_before_each_keeper_restart_and_journals_refusals() {
    let fixture = Fixture::new();
    let seq = fixture.sequence(REV);
    let mut fake = Fake::default();
    let step = Step::TreeAndKeeper;
    seed(&seq, &mut fake, step);

    for (direction, request) in [
        (Direction::Forward, Request::apply(step)),
        (Direction::Rollback, Request::rollback(step)),
    ] {
        fake.calls.clear();
        fake.keeper_memory_low = true;
        assert!(matches!(
            seq.execute(&mut fake, request),
            Err(Fault::Refused(reason)) if reason == "keeper memory below fixture floor"
        ));
        assert!(fake.calls.ends_with(&[
            ("pre", step, Host::Controller, direction),
            ("memory", step, Host::Controller, direction),
        ]));
        assert!(!fake
            .calls
            .iter()
            .any(|(phase, ..)| matches!(*phase, "tree" | "mutate")));
        assert_eq!(seq.status().unwrap().state(step), State::Partial);
        let journal: serde_json::Value =
            serde_json::from_slice(&fs::read(&fixture.journal).unwrap()).unwrap();
        let entry = journal["entries"].as_array().unwrap().last().unwrap();
        assert_eq!(entry["step"], "tree-and-keeper");
        assert_eq!(entry["direction"], serde_json::to_value(direction).unwrap());
        assert!(entry["reason"]
            .as_str()
            .unwrap()
            .contains("keeper memory below fixture floor"));

        fake.calls.clear();
        fake.keeper_memory_low = false;
        seq.execute(&mut fake, request).unwrap();
        assert!(fake.calls.ends_with(&[
            ("memory", step, Host::Controller, direction),
            ("mutate", step, Host::Controller, direction),
            ("read", step, Host::Controller, direction),
        ]));
    }
    assert_eq!(seq.status().unwrap().state(step), State::Pending);
}

#[test]
fn rollout_contract_keeps_the_attended_step_order_and_names() {
    assert_eq!(
        serde_json::to_value(Step::ALL).unwrap(),
        serde_json::json!([
            "hold-timers",
            "backups",
            "verify-merge",
            "fix-host-sync",
            "install-controller",
            "install-build-host",
            "install-workstation",
            "migrate-schema",
            "tree-and-keeper",
            "sync-other-hosts",
            "host-sync-controller",
            "release-timers"
        ])
    );
}
