use pg_session_supervisor::{
    Beat, Budget, Denial, Input, Invariant, Life, Occurrence, ParamError, Params, ReceiptState,
    Stage, Supervisor, UrgentClass,
};

const ROLE: &str = "sample";

fn build(params: Params) -> Result<Supervisor, ParamError> {
    Supervisor::new(ROLE.to_owned(), ["job".to_owned()], params)
}

fn pending_at_takeover() -> Supervisor {
    let mut params = Params::production(vec![UrgentClass::GoRow]);
    params.budgets[0] = Budget {
        takeover_secs: 50,
        alarm_secs: 70,
        bound_secs: 90,
    };
    let mut supervisor = build(params).unwrap();
    for input in [
        Input::Shadow,
        Input::Occur { event: 0 },
        Input::Advance { at: 70 },
        Input::Pass,
    ] {
        supervisor.apply(ROLE, input).unwrap();
    }
    supervisor
}

#[test]
fn missing_receipt_at_70_takes_over_without_an_alarm() {
    let mut supervisor = pending_at_takeover();
    let urgent = supervisor.urgent(ROLE, 0).unwrap();
    assert_eq!(urgent.fallback_at, Some(70));
    assert_eq!(urgent.operator_at, None);
    assert_eq!(urgent.session_at, None);
    assert!(supervisor.projection(ROLE).unwrap().wake_pending);

    supervisor
        .apply(ROLE, Input::WakeLost { owner: 1 })
        .unwrap();
    supervisor.apply(ROLE, Input::Pass).unwrap();
    assert!(supervisor.projection(ROLE).unwrap().wake_pending);
    let urgent = supervisor.urgent(ROLE, 0).unwrap();
    assert_eq!((urgent.fallback_at, urgent.operator_at), (Some(70), None));
}

#[test]
fn missing_receipt_at_90_alarms_once() {
    let mut supervisor = pending_at_takeover();
    supervisor.apply(ROLE, Input::Advance { at: 80 }).unwrap();
    supervisor.apply(ROLE, Input::Pass).unwrap();
    assert_eq!(supervisor.urgent(ROLE, 0).unwrap().operator_at, None);
    supervisor.apply(ROLE, Input::Advance { at: 90 }).unwrap();
    for _ in 0..2 {
        supervisor.apply(ROLE, Input::Pass).unwrap();
        let urgent = supervisor.urgent(ROLE, 0).unwrap();
        assert_eq!((urgent.operator_at, urgent.session_at), (Some(90), None));
    }
    supervisor.apply(ROLE, Input::Receive { owner: 1 }).unwrap();
    let urgent = supervisor.urgent(ROLE, 0).unwrap();
    assert_eq!(
        (urgent.operator_at, urgent.session_at),
        (Some(90), Some(90))
    );
    assert!(supervisor
        .projection(ROLE)
        .unwrap()
        .urgent_violations
        .is_empty());
}

#[test]
fn a_receipt_at_90_before_the_pass_meets_the_ceiling_without_an_alarm() {
    let mut supervisor = pending_at_takeover();
    supervisor.apply(ROLE, Input::Advance { at: 90 }).unwrap();
    supervisor.apply(ROLE, Input::Receive { owner: 1 }).unwrap();
    supervisor.apply(ROLE, Input::Pass).unwrap();
    let urgent = supervisor.urgent(ROLE, 0).unwrap();
    assert_eq!((urgent.operator_at, urgent.session_at), (None, Some(90)));
    assert!(supervisor
        .projection(ROLE)
        .unwrap()
        .urgent_violations
        .is_empty());
}

#[test]
fn window_delivers_distinct_occurrence_ids_once() {
    let mut supervisor = build(Params::production(vec![])).unwrap();
    let follow_up = Input::FollowUp {
        owner: 1,
        job: "job".to_owned(),
        at: 30,
    };
    let heartbeat = Input::Beat {
        owner: 1,
        beat: Beat::RouterHeartbeat,
        at: 30,
    };
    let build_beat = Input::Beat {
        owner: 1,
        beat: Beat::BuildL1,
        at: 30,
    };
    supervisor.apply(ROLE, Input::Shadow).unwrap();
    for input in [&follow_up, &heartbeat, &build_beat] {
        supervisor.apply(ROLE, input.clone()).unwrap();
    }
    supervisor.apply(ROLE, Input::WindowEnd).unwrap();
    assert!(!supervisor.projection(ROLE).unwrap().wake_pending);

    supervisor.apply(ROLE, Input::Advance { at: 30 }).unwrap();
    supervisor.apply(ROLE, Input::WindowEnd).unwrap();
    let view = supervisor.projection(ROLE).unwrap();
    assert!(view.wake_pending);
    assert_eq!(
        view.queued_occurrences,
        vec![
            &Occurrence::FollowUp("job".to_owned(), 30),
            &Occurrence::Beat(Beat::RouterHeartbeat, 30),
            &Occurrence::Beat(Beat::BuildL1, 30),
        ]
    );

    supervisor.apply(ROLE, Input::Receive { owner: 1 }).unwrap();
    for input in [follow_up, heartbeat, build_beat, Input::WindowEnd] {
        supervisor.apply(ROLE, input).unwrap();
    }
    let view = supervisor.projection(ROLE).unwrap();
    assert!(view.queued_occurrences.is_empty());
    assert!(!view.wake_pending);
}

#[test]
fn refuses_periods_that_cannot_meet_both_bounds() {
    let mut params = Params::production(vec![UrgentClass::GoRow]);
    params.budgets = [Budget {
        takeover_secs: 50,
        alarm_secs: 70,
        bound_secs: 90,
    }; 6];
    assert!(build(params.clone()).is_ok());

    params.supervisor_secs = 30;
    assert_eq!(build(params), Err(ParamError::SupervisorTooSlow));

    let mut params = Params::production(vec![UrgentClass::GoRow]);
    params.budgets[UrgentClass::GoRow as usize] = Budget {
        takeover_secs: 80,
        alarm_secs: 90,
        bound_secs: 90,
    };
    assert_eq!(build(params), Err(ParamError::SupervisorTooSlow));

    let mut params = Params::production(vec![UrgentClass::GoRow]);
    params.supervisor_secs = 10;
    params.budgets[UrgentClass::GoRow as usize] = Budget {
        takeover_secs: 70,
        alarm_secs: 80,
        bound_secs: 90,
    };
    assert_eq!(build(params), Err(ParamError::TakeoverTooLate));
}

#[test]
fn waiter_retry_preserves_its_original_payload_and_scope() {
    let mut supervisor = build(Params::production(vec![UrgentClass::GoRow; 2])).unwrap();
    assert!(supervisor.projection("other").is_none());
    assert!(supervisor.urgent("other", 0).is_none());
    assert!(supervisor.urgent(ROLE, 2).is_none());
    for input in [
        Input::Shadow,
        Input::Occur { event: 0 },
        Input::Detect { event: 0 },
        Input::StopHook {
            owner: 1,
            job: "job".to_owned(),
        },
        Input::WaitReceipt {
            owner: 1,
            attempt: 1,
            job: "job".to_owned(),
        },
        Input::WakeLost { owner: 1 },
        Input::Occur { event: 1 },
        Input::Detect { event: 1 },
        Input::Pass,
        Input::Receive { owner: 1 },
    ] {
        supervisor.apply(ROLE, input).unwrap();
    }
    assert_eq!(supervisor.urgent(ROLE, 0).unwrap().stage, Stage::Received);
    assert_eq!(supervisor.urgent(ROLE, 1).unwrap().stage, Stage::Detected);
    assert_eq!(
        supervisor
            .projection(ROLE)
            .unwrap()
            .last_receipt
            .unwrap()
            .state,
        ReceiptState::Delivered
    );
}

#[test]
fn rollback_cancels_pending_shadow_receipt_wakes() {
    let mut supervisor = build(Params::production(vec![])).unwrap();
    for input in [
        Input::Shadow,
        Input::StopHook {
            owner: 1,
            job: "job".to_owned(),
        },
        Input::WaitReceipt {
            owner: 1,
            attempt: 1,
            job: "job".to_owned(),
        },
        Input::Rollback,
    ] {
        supervisor.apply(ROLE, input).unwrap();
    }
    let off = supervisor.projection(ROLE).unwrap();
    assert!(!off.wake_pending);
    assert_eq!(off.last_receipt.unwrap().state, ReceiptState::Canceled);
    supervisor.apply(ROLE, Input::Shadow).unwrap();
    supervisor.apply(ROLE, Input::Pass).unwrap();
    assert!(!supervisor.projection(ROLE).unwrap().wake_pending);
}

#[test]
fn busy_owner_keeps_the_missed_urgent_receipt_visible() {
    let mut supervisor = build(Params::production(vec![UrgentClass::GoRow])).unwrap();
    for input in [
        Input::Shadow,
        Input::FollowUp {
            owner: 1,
            job: "job".to_owned(),
            at: 0,
        },
        Input::WindowEnd,
        Input::Pass,
        Input::TurnStarted { owner: 1 },
        Input::Occur { event: 0 },
        Input::Advance { at: 40 },
        Input::Pass,
        Input::Advance { at: 60 },
        Input::Pass,
        Input::Advance { at: 90 },
        Input::Pass,
        Input::Advance { at: 100 },
        Input::Receive { owner: 1 },
    ] {
        supervisor.apply(ROLE, input).unwrap();
    }
    let view = supervisor.projection(ROLE).unwrap();
    assert_eq!(view.life, Life::Active);
    assert_eq!(view.urgent_violations, vec![Invariant::SessionBound]);
    let urgent = supervisor.urgent(ROLE, 0).unwrap();
    assert_eq!(
        (urgent.operator_at, urgent.session_at),
        (Some(90), Some(100))
    );
}

#[test]
fn adoption_carries_fallback_without_manufacturing_a_receipt() {
    let mut supervisor = build(Params::production(vec![UrgentClass::GoRow])).unwrap();
    for input in [
        Input::Shadow,
        Input::Recycle { owner: 1, slot: 3 },
        Input::Quiesced { owner: 1, slot: 3 },
        Input::Occur { event: 0 },
        Input::Advance { at: 40 },
        Input::Pass,
    ] {
        supervisor.apply(ROLE, input).unwrap();
    }
    let retired = supervisor.projection(ROLE).unwrap();
    assert_eq!(retired.life, Life::Stopped);
    assert!(!retired.wake_pending);
    assert_eq!(
        supervisor.apply(ROLE, Input::Receive { owner: 1 }),
        Err(Denial::Quiescence),
    );
    assert_eq!(supervisor.urgent(ROLE, 0).unwrap().fallback_at, Some(40));
    supervisor
        .apply(ROLE, Input::Adopt { owner: 1, slot: 3 })
        .unwrap();
    assert!(supervisor.projection(ROLE).unwrap().wake_pending);
    assert_eq!(supervisor.urgent(ROLE, 0).unwrap().session_at, None);
    assert_eq!(
        supervisor.apply(ROLE, Input::Receive { owner: 1 }),
        Err(Denial::Owner)
    );
    supervisor.apply(ROLE, Input::Receive { owner: 2 }).unwrap();
    assert_eq!(supervisor.urgent(ROLE, 0).unwrap().session_at, Some(40));
}

#[test]
fn role_policy_and_go_are_separate_gates() {
    let mut shadow_only = build(Params::production(vec![])).unwrap();
    assert_eq!(
        shadow_only.apply(ROLE, Input::GrantGo),
        Err(Denial::RoleMode)
    );
    assert_eq!(
        shadow_only.apply(ROLE, Input::Active),
        Err(Denial::RoleMode)
    );

    let mut eligible = Supervisor::new_with_policy(
        ROLE.to_owned(),
        [],
        Params::production(vec![]),
        pg_session_supervisor::RolePolicy::ExplicitGo,
    )
    .unwrap();
    assert_eq!(eligible.apply("other", Input::GrantGo), Err(Denial::Scope));
    assert_eq!(eligible.apply(ROLE, Input::Active), Err(Denial::Transition));
}
