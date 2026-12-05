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

fn activate(count: usize) -> Model {
    let mut m = Model::new(Params::production(vec![UrgentClass::GoRow; count])).unwrap();
    steps(&mut m, &[GrantGo, Activate]);
    m
}

/// The first session took a turn, armed its wait and is idle.
fn armed(count: usize) -> Model {
    let mut m = activate(count);
    steps(&mut m, &[Nudge, BeginTurn, Arm, EndTurn]);
    m
}

const ADOPT: [Event; 4] = [CardReady, BeginRecycle, ConfirmRecycle, AdoptRecycle];

#[test]
fn adoption_leaves_undetected_and_unread_urgent_events_pending() {
    let mut m = activate(2);
    steps(&mut m, &[Occur(0), Occur(1), Detect(1)]);
    ticks(&mut m, 10);
    steps(&mut m, &ADOPT);
    assert_eq!(m.current_slot(), 1);
    assert_eq!((m.session_secs(0), m.session_secs(1)), (None, None));
    assert_eq!((m.age_secs(0), m.age_secs(1)), (10, 10));
    assert_eq!((m.stage(0), m.stage(1)), (Stage::Occurred, Stage::Detected));
    // The successor's own urgent waiter fires before its quiet deadline.
    steps(
        &mut m,
        &[
            Nudge, BeginTurn, Arm, EndTurn, WaiterFire, BeginTurn, Receive,
        ],
    );
    assert_eq!(m.session_secs(1), Some(10));
    assert_eq!((m.stage(0), m.session_secs(0)), (Stage::Occurred, None));
}

#[test]
fn exhausted_slots_raise_an_alarm_and_keep_the_direct_message() {
    let mut m = activate(0);
    steps(&mut m, &[Crash, BeginRecycle, AbortRecycle, Message]);
    assert_eq!(m.slots_used(), 2);
    steps(&mut m, &[Tick]);
    assert!(!m.violations().contains(&Invariant::Unattended));
    steps(&mut m, &[Tick]);
    assert!(m.violations().contains(&Invariant::Unattended));
    refused(&mut m, Tick, Denied::Deadline);
    steps(&mut m, &[SlotExhaustedAlarm]);
    assert!(m.slot_alarm());
    assert!(m.violations().is_empty());
    ticks(&mut m, 30);
    refused(&mut m, SlotExhaustedAlarm, Denied::Guard);
    refused(&mut m, BeginRecycle, Denied::Guard);
    assert_eq!(
        m.message(0),
        Some(Message {
            location: Location::Inbox,
            read: false,
            handled: false
        })
    );
}

#[test]
fn rollback_and_revoke_go_abort_pending_recycles_and_preserve_cleanup() {
    for off in [Rollback, RevokeGo] {
        for confirmed in [false, true] {
            let mut m = activate(0);
            steps(&mut m, &[CardReady, BeginRecycle]);
            if confirmed {
                steps(&mut m, &[ConfirmRecycle]);
            }
            steps(&mut m, &[off]);
            assert_eq!(m.recycle_phase(), None, "{off:?}");
            assert_eq!((m.current_slot(), m.slot_live(0)), (0, true));
            assert!(!m.slot_live(1), "{off:?}: the successor stops");
            refused(&mut m, ConfirmRecycle, Denied::Guard);
            refused(&mut m, AdoptRecycle, Denied::Guard);
        }
        let mut m = activate(0);
        steps(&mut m, &ADOPT);
        assert_eq!(m.recycle_phase(), Some(Phase::StopPending));
        steps(&mut m, &[off]);
        assert_eq!(m.mode(), Mode::Off);
        assert_eq!(m.current_slot(), 1, "{off:?}: the successor stays current");
        assert_eq!(m.recycle_phase(), Some(Phase::StopPending));
        steps(&mut m, &[StopFail]);
        assert!(m.slot_live(0) && m.slot_live(1));
        steps(&mut m, &[StopOk]);
        assert!(
            !m.slot_live(0) && m.slot_live(1),
            "only the fenced predecessor stops"
        );
        assert_eq!(m.recycle_phase(), None);
        refused(&mut m, StopOk, Denied::Guard);
    }
}

#[test]
fn stopped_successor_requires_abort_before_adoption() {
    for confirmed in [false, true] {
        let mut m = activate(0);
        steps(&mut m, &[CardReady, BeginRecycle]);
        if confirmed {
            steps(&mut m, &[ConfirmRecycle]);
        }
        let phase = m.recycle_phase();
        steps(&mut m, &[CrashSlot(1)]);
        assert_eq!(m.recycle_phase(), phase, "the reservation awaits abort");
        refused(&mut m, ConfirmRecycle, Denied::Guard);
        refused(&mut m, AdoptRecycle, Denied::Guard);
        refused(&mut m, CrashSlot(0), Denied::Guard);
        assert_eq!((m.current_slot(), m.life()), (0, Life::Idle));
        steps(&mut m, &[AbortRecycle]);
        assert_eq!(m.recycle_phase(), None);
        assert_eq!((m.current_slot(), m.life()), (0, Life::Idle));
        assert_eq!(m.slots_used(), 2);
        assert!(!m.slot_live(1));
    }
}

#[test]
fn direct_message_requires_current_read_and_records_one_effect() {
    let mut m = activate(0);
    steps(&mut m, &[Message]);
    steps(&mut m, &ADOPT);
    assert_eq!(
        m.message(0),
        Some(Message {
            location: Location::Slot(1),
            read: false,
            handled: false
        })
    );
    steps(&mut m, &[Nudge, BeginTurn]);
    refused(&mut m, HandleMsg { msg: 0, session: 1 }, Denied::Guard);
    refused(&mut m, ReadMsg { msg: 0, session: 0 }, Denied::Guard);
    refused(&mut m, HandleMsg { msg: 0, session: 0 }, Denied::Guard);
    steps(
        &mut m,
        &[
            ReadMsg { msg: 0, session: 1 },
            HandleMsg { msg: 0, session: 1 },
        ],
    );
    assert!(m.message(0).unwrap().handled);
    let once = m.clone();
    refused(&mut m, HandleMsg { msg: 0, session: 1 }, Denied::Guard);
    assert_eq!(m, once);
}

#[test]
fn quiet_window_refuses_early_fire_and_requires_a_fresh_interval() {
    let mut m = armed(0);
    let first = m.live_arm().unwrap();
    assert_eq!(first, (0, 0));
    let end = |(slot, arm): (u8, u16)| WindowEnd { slot, arm };
    refused(&mut m, end(first), Denied::Guard);
    ticks(&mut m, WINDOW_SECS - TICK_SECS);
    refused(&mut m, end(first), Denied::Guard);
    steps(&mut m, &[Tick, end(first)]);
    assert!(m.wake_pending());
    assert_eq!(m.live_arm(), None);
    refused(&mut m, end(first), Denied::Guard);
    steps(&mut m, &[BeginTurn, Arm, EndTurn]);
    let next = m.live_arm().unwrap();
    assert_eq!(next, (0, 1));
    refused(&mut m, end(next), Denied::Guard);

    // Crash, adoption and rollback each cancel the live countdown.
    let crashed = |m: &mut Model| steps(m, &[Crash, BeginRecycle, ConfirmRecycle, AdoptRecycle]);
    let adopted = |m: &mut Model| steps(m, &ADOPT);
    let rolled_back = |m: &mut Model| steps(m, &[Rollback, Activate]);
    let fixtures: [(&dyn Fn(&mut Model), u8); 3] =
        [(&crashed, 1), (&adopted, 1), (&rolled_back, 0)];
    for (cancel, slot) in fixtures {
        let mut m = armed(0);
        let stale = m.live_arm().unwrap();
        cancel(&mut m);
        assert_eq!(m.live_arm(), None);
        steps(&mut m, &[Nudge, BeginTurn, Arm, EndTurn]);
        let fresh = m.live_arm().unwrap();
        assert_eq!(fresh, (slot, 1));
        ticks(&mut m, WINDOW_SECS);
        refused(&mut m, end(stale), Denied::Guard);
        steps(&mut m, &[end(fresh)]);
        assert!(m.wake_pending());
    }
}

#[test]
fn adoption_revokes_the_wait_and_carries_a_late_unhandled_message() {
    let mut m = activate(0);
    steps(&mut m, &[Nudge, BeginTurn, Arm]);
    refused(&mut m, BeginRecycle, Denied::Guard);
    steps(&mut m, &[EndTurn, CardReady, BeginRecycle, ConfirmRecycle]);
    // The message arrives after the forwarding snapshot.
    steps(&mut m, &[Message, AdoptRecycle]);
    assert_eq!(m.live_arm(), None);
    assert_eq!(
        m.message(0),
        Some(Message {
            location: Location::Slot(1),
            read: false,
            handled: false
        })
    );
    steps(&mut m, &[StopFail]);
    assert_eq!(m.live_arm(), None);
    assert_eq!(m.recycle_phase(), Some(Phase::StopPending));
    refused(&mut m, WindowEnd { slot: 0, arm: 0 }, Denied::Guard);
}

#[test]
fn recycle_launch_deadline_requires_abort() {
    let production = Params::production(Vec::new());
    assert_eq!(
        (
            production.slots,
            production.launch_secs,
            production.window_secs
        ),
        (2, 30, 600)
    );
    let invalid = |change: fn(&mut Params)| {
        let mut p = Params::production(Vec::new());
        change(&mut p);
        p.check()
    };
    assert_eq!(invalid(|p| p.launch_secs = 0), Err(ParamError::Tick));
    assert_eq!(invalid(|p| p.window_secs = 605), Err(ParamError::Tick));
    assert_eq!(invalid(|p| p.window_secs = 2010), Err(ParamError::Range));
    assert_eq!(invalid(|p| p.slots = 0), Err(ParamError::Range));
    assert_eq!(invalid(|p| p.slots = 4), Err(ParamError::Range));
    assert_eq!(invalid(|p| p.slots = 3), Ok(()));

    for confirm_first in [false, true] {
        let mut m = armed(0);
        steps(&mut m, &[CardReady, BeginRecycle]);
        if confirm_first {
            steps(&mut m, &[Tick, ConfirmRecycle, Tick, Tick]);
            refused(&mut m, AdoptRecycle, Denied::Guard);
        } else {
            ticks(&mut m, LAUNCH_SECS);
            refused(&mut m, ConfirmRecycle, Denied::Guard);
        }
        refused(&mut m, Tick, Denied::Deadline);
        steps(&mut m, &[AbortRecycle]);
        assert_eq!(m.recycle_phase(), None);
        assert_eq!(m.slots_used(), 2);
        assert!(!m.slot_live(1));
        steps(&mut m, &[Tick]);
    }
}
