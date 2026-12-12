use pg_session_cutover_model::{Event::*, *};

fn steps(m: &mut Model, events: &[Event]) {
    for &event in events {
        m.apply(event)
            .unwrap_or_else(|why| panic!("{event:?}: {why:?}"));
    }
}

fn ticks(m: &mut Model, secs: u16) {
    for _ in 0..secs / TICK_SECS {
        steps(m, &[Tick]);
    }
}

fn refused(m: &mut Model, event: Event, why: Denied) {
    let before = m.clone();
    assert_eq!(m.apply(event), Err(why), "{event:?}");
    assert_eq!(*m, before, "{event:?}");
}

fn params(count: usize) -> Params {
    Params::production(vec![UrgentClass::GoRow; count])
}

fn activate(p: Params) -> Model {
    let mut m = Model::new(p).unwrap();
    steps(&mut m, &[GrantGo, Activate]);
    m
}

fn dead_at_bound(count: usize) -> Model {
    let mut m = activate(params(count));
    steps(&mut m, &[Occur(0), Crash]);
    ticks(&mut m, 40);
    steps(&mut m, &[Escalate(0)]);
    ticks(&mut m, 20);
    steps(&mut m, &[Alarm(0)]);
    ticks(&mut m, 30);
    m
}

#[test]
fn dead_escalated_event_cannot_reach_a_100s_receipt() {
    let mut m = dead_at_bound(1);
    assert_eq!(m.life(), Life::Stopped);
    assert_eq!((m.age_secs(0), m.operator_secs(0)), (90, Some(60)));
    assert_eq!(m.session_secs(0), None);
    refused(&mut m, Tick, Denied::Deadline);
    steps(&mut m, &[Recover, Tick]);
    assert_eq!(m.session_secs(0), Some(90));
    assert!(m.violations().is_empty());
}

/// Both replacement paths require an active cutover and a quiescent predecessor.
#[test]
fn timed_recovery_obeys_the_recycle_authorization() {
    let stopped = dead_at_bound(1);
    for disable in [Rollback, RevokeGo] {
        let mut m = stopped.clone();
        steps(&mut m, &[disable]);
        refused(&mut m, BeginRecycle, Denied::Guard);
        refused(&mut m, Recover, Denied::Guard);
    }

    let mut m = stopped;
    steps(&mut m, &[AdoptStopped]);
    refused(&mut m, BeginRecycle, Denied::Guard);
    refused(&mut m, Recover, Denied::Guard);
    steps(&mut m, &[CardReady, Recover]);
    assert_eq!(m.current_slot(), 1);
    assert_eq!(m.session_secs(0), Some(90));
    assert!(m.violations().is_empty());
}

#[test]
fn fired_urgent_wake_allows_working_time_to_advance() {
    let mut m = activate(params(2));
    steps(&mut m, &[Nudge, BeginTurn, Arm, EndTurn]);
    steps(&mut m, &[Occur(0), Detect(0), WaiterFire]);
    let mut lost = m.clone();
    assert_eq!(m.stage(0), Stage::Queued);
    steps(&mut m, &[Occur(1), Detect(1), BeginTurn, Tick]);
    assert_eq!(
        (m.stage(0), m.age_secs(0), m.session_secs(0)),
        (Stage::Fired, 10, None)
    );
    steps(&mut m, &[Receive]);
    assert_eq!(
        (m.session_secs(0), m.session_secs(1), m.operator_secs(0)),
        (Some(10), None, None)
    );

    steps(&mut lost, &[Tick]);
    steps(&mut lost, &[WakeLost, Nudge, BeginTurn, Receive]);
    assert_eq!(
        (lost.stage(0), lost.session_secs(0)),
        (Stage::Detected, None)
    );
}

#[test]
fn overdue_urgent_event_blocks_reactivation() {
    for off in [Rollback, RevokeGo] {
        let mut m = activate(params(1));
        steps(&mut m, &[off, Occur(0), BeginTurn]);
        if off == RevokeGo {
            refused(&mut m, Activate, Denied::Guard);
            steps(&mut m, &[GrantGo]);
        }
        ticks(&mut m, 50);
        assert!(m.clone().apply(Activate).is_ok());
        ticks(&mut m, 10);
        refused(&mut m, Activate, Denied::Overdue);
        ticks(&mut m, 40);
        refused(&mut m, Activate, Denied::Overdue);
        steps(&mut m, &[Receive, Activate]);
        assert_eq!((m.mode(), m.session_secs(0)), (Mode::Active, Some(100)));
        assert!(m.violations().is_empty());
    }

    let mut m = dead_at_bound(1);
    steps(&mut m, &[Rollback]);
    refused(&mut m, Activate, Denied::Overdue);
}

#[test]
fn go_and_lease_use_distinct_a3_budgets() {
    let mut p = params(2);
    p.events[1] = UrgentClass::LeaseMargin;
    p.budgets[UrgentClass::GoRow as usize] = Budget {
        takeover_secs: 20,
        alarm_secs: 40,
        bound_secs: 60,
    };
    let mut m = activate(p);
    steps(&mut m, &[Nudge, BeginTurn, Occur(0), Occur(1)]);
    ticks(&mut m, 20);
    steps(&mut m, &[Escalate(0)]);
    refused(&mut m, Escalate(1), Denied::Guard);
    ticks(&mut m, 20);
    steps(&mut m, &[Alarm(0)]);
    refused(&mut m, Alarm(1), Denied::Guard);
    ticks(&mut m, 20);
    steps(&mut m, &[Escalate(1), Alarm(1)]);
    assert!(m.violations().is_empty());
    ticks(&mut m, 10);
    steps(&mut m, &[Receive]);
    assert_eq!(
        (m.operator_secs(0), m.operator_secs(1)),
        (Some(40), Some(60))
    );
    assert_eq!(m.violations(), vec![Invariant::SessionBound]);
}

#[test]
fn starting_a_turn_at_the_bound_keeps_the_session_deadline() {
    let mut m = activate(params(1));
    steps(&mut m, &[Occur(0)]);
    for actions in [&[][..], &[Escalate(0)], &[Alarm(0)], &[]] {
        ticks(&mut m, 20);
        steps(&mut m, actions);
        steps(&mut m, &[Nudge, WakeLost]);
    }
    ticks(&mut m, 10);
    refused(&mut m, Tick, Denied::Deadline);
    steps(&mut m, &[Nudge, BeginTurn]);
    assert_eq!(m.age_secs(0), 90);
    ticks(&mut m, 10);
    assert_eq!((m.age_secs(0), m.session_secs(0)), (100, None));
    assert_eq!(m.violations(), vec![Invariant::SessionBound]);
}

#[test]
fn recovery_acknowledges_only_delivered_events() {
    let mut m = dead_at_bound(2);
    steps(&mut m, &[Occur(1), Recover]);
    assert_eq!(m.session_secs(0), Some(90));
    assert_eq!((m.stage(1), m.session_secs(1)), (Stage::Occurred, None));
}

fn retry(off: Event) {
    let mut m = activate(params(1));
    steps(&mut m, &[Occur(0), off, WakeLost]);
    for _ in 0..2 {
        ticks(&mut m, 20);
        assert_eq!(m.mode(), Mode::Off);
        refused(&mut m, Tick, Denied::Deadline);
        steps(&mut m, &[Nudge, WakeLost]);
    }
    steps(&mut m, &[Nudge, BeginTurn, Receive, EndTurn]);
    assert_eq!(m.session_secs(0), Some(40));
    refused(&mut m, Nudge, Denied::Guard);
    ticks(&mut m, 30);
}

#[test]
fn retry_deadline_survives_rollback() {
    retry(Rollback);
}

#[test]
fn retry_deadline_survives_lost_go() {
    retry(RevokeGo);
}

#[test]
fn working_time_and_missed_receipt_persist_past_the_bound() {
    let mut m = activate(params(2));
    steps(&mut m, &[Nudge, BeginTurn, Occur(0)]);
    ticks(&mut m, 40);
    steps(&mut m, &[Escalate(0)]);
    ticks(&mut m, 20);
    steps(&mut m, &[Alarm(0)]);
    ticks(&mut m, 30);
    steps(&mut m, &[Occur(1)]);
    refused(&mut m, Recover, Denied::Guard);
    ticks(&mut m, 10);
    assert_eq!((m.age_secs(0), m.age_secs(1)), (100, 10));
    assert_eq!(m.violations(), vec![Invariant::SessionBound]);
    let mut idle = m.clone();
    steps(&mut idle, &[EndTurn, Tick]);
    assert_eq!(idle.violations(), vec![Invariant::SessionBound]);
    steps(&mut m, &[Receive, EndTurn, Rollback, Tick]);
    assert_eq!((m.session_secs(0), m.session_secs(1)), (Some(100), None));
    assert_eq!(m.violations(), vec![Invariant::SessionBound]);
}

#[test]
fn an_alarm_alone_does_not_supply_a_successor_receipt() {
    let mut m = activate(params(1));
    steps(&mut m, &[Occur(0), Crash]);
    ticks(&mut m, 60);
    steps(&mut m, &[Alarm(0)]);
    assert_eq!((m.operator_secs(0), m.session_secs(0)), (Some(60), None));
    refused(&mut m, Recover, Denied::Guard);
    refused(&mut m, Tick, Denied::Deadline);
    steps(&mut m, &[Escalate(0), Recover]);
    assert_eq!(m.session_secs(0), Some(60));
}

#[test]
fn alarm_is_valid_at_the_exact_latest_bound() {
    let mut p = params(1);
    p.budgets[UrgentClass::GoRow as usize] = Budget {
        takeover_secs: 50,
        alarm_secs: 70,
        bound_secs: 90,
    };
    let mut invalid = p.clone();
    invalid.budgets[0].bound_secs = 100;
    assert_eq!(invalid.check(), Err(ParamError::OverRuling));
    invalid.budgets[0].bound_secs = 80;
    assert_eq!(invalid.check(), Err(ParamError::SupervisorTooSlow));
    let mut m = activate(p);
    steps(&mut m, &[Occur(0), Crash]);
    ticks(&mut m, 70);
    steps(&mut m, &[Escalate(0)]);
    ticks(&mut m, 20);
    assert_eq!(m.age_secs(0), 90);
    assert!(m.violations().is_empty());
    refused(&mut m, Tick, Denied::Deadline);
    steps(&mut m, &[Alarm(0), Recover, Tick]);
    assert_eq!(
        (m.operator_secs(0), m.session_secs(0)),
        (Some(90), Some(90))
    );
}
