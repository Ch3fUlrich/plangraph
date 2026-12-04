use pg_session_supervisor::{
    Denial, FollowUpState, Input, Life, Mode, Params, Supervisor, UrgentClass,
};

#[test]
fn shadow_projection_observes_handoff_without_dispatching_or_acknowledging() {
    const ROLE: &str = "synthetic-role";
    const JOB: &str = "synthetic-job";
    let mut supervisor = Supervisor::new(
        ROLE.to_owned(),
        [JOB.to_owned()],
        Params::production(vec![UrgentClass::GoRow]),
    )
    .unwrap();
    for input in [
        Input::Shadow,
        Input::FollowUp {
            owner: 1,
            job: JOB.to_owned(),
            at: 40,
        },
        Input::Recycle { owner: 1, slot: 7 },
        Input::Quiesced { owner: 1, slot: 7 },
        Input::Occur { event: 0 },
        Input::Advance { at: 40 },
        Input::Pass,
    ] {
        supervisor.apply(ROLE, input).unwrap();
    }

    let quiesced = supervisor.clone();
    assert!(supervisor.projection("another-role").is_none());
    assert!(supervisor.urgent("another-role", 0).is_none());
    let view = supervisor.projection(ROLE).unwrap();
    assert_eq!(view.fence(), 1);
    assert_eq!(view.life, Life::Stopped);
    assert!(!view.wake_pending);
    assert!(view.adoption.unwrap().quiesced);
    assert_eq!(view.follow_ups[JOB].state, FollowUpState::Scheduled);
    assert_eq!(supervisor.urgent(ROLE, 0).unwrap().fallback_at, Some(40));
    assert_eq!(supervisor, quiesced);

    supervisor
        .apply(ROLE, Input::Adopt { owner: 1, slot: 7 })
        .unwrap();
    supervisor.apply(ROLE, Input::WindowEnd).unwrap();
    supervisor.apply(ROLE, Input::Pass).unwrap();
    let queued = supervisor.clone();
    for _ in 0..2 {
        let view = supervisor.projection(ROLE).unwrap();
        assert_eq!(view.role, ROLE);
        assert_eq!(view.mode, Mode::Shadow);
        assert_eq!(view.now, 40);
        assert_eq!(view.fence(), 2);
        assert_eq!(view.life, Life::Idle);
        assert!(view.adoption.is_none());
        assert!(view.wake_pending);
        assert_eq!(view.follow_ups[JOB].state, FollowUpState::Queued);
        assert_eq!(supervisor.urgent(ROLE, 0).unwrap().session_at, None);
        assert_eq!(supervisor, queued);
    }

    assert_eq!(
        supervisor.apply(ROLE, Input::Receive { owner: 1 }),
        Err(Denial::Owner)
    );
    assert_eq!(supervisor, queued);
    supervisor.apply(ROLE, Input::Receive { owner: 2 }).unwrap();
    let received = supervisor.projection(ROLE).unwrap();
    assert!(!received.wake_pending);
    assert_eq!(received.follow_ups[JOB].state, FollowUpState::Received);
    assert_eq!(supervisor.urgent(ROLE, 0).unwrap().session_at, Some(40));
}
