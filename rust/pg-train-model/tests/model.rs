use pg_train_model::*;

#[path = "support/protected_go.rs"]
mod protected_go;

fn part(id: u64, head: u64) -> PartHead {
    PartHead { id, head }
}

fn main_run(order: u64, tip: u64, green: bool) -> MainRun {
    MainRun { order, tip, green }
}

fn ready(model: &mut Model, head: PartHead, parent: Option<PartHead>, seat: u64) {
    model.register(head, parent);
    model.accept_part(head, seat).unwrap();
}

fn binding(train: u64, base: u64, head: u64) -> Binding {
    Binding {
        train,
        base,
        head,
        tree: head + 1,
        manifest: head + 2,
    }
}

fn attempt(run: u64, number: u32) -> Attempt {
    Attempt { run, number }
}

fn pushed() -> (Model, Evidence) {
    let mut model = Model::new(main_run(1, 10, true));
    ready(&mut model, part(1, 11), None, 1);
    assert_eq!(model.freeze(1, 4).unwrap(), vec![part(1, 11)]);
    let train = binding(1, 10, 20);
    model.push(train).unwrap();
    model.observe_attempt(train, attempt(1, 1)).unwrap();
    model.accept_delta(train, 2).unwrap();
    (
        model,
        Evidence {
            replay: train,
            suite: SuiteReceipt {
                binding: train,
                attempt: attempt(1, 1),
                verdict: SuiteVerdict::FullGreen,
            },
            delta_seat: 2,
        },
    )
}

#[test]
fn green_train_publishes_a_row_that_the_merge_gate_consumes_once() {
    let (mut model, evidence) = pushed();
    let train = evidence.replay;
    assert_eq!(model.land(train), Err(Refusal::GoMissing));
    let row = model.publish_go(evidence).unwrap();
    assert_eq!(row.binding(), train);
    assert_eq!(model.publish_go(evidence), Ok(row));
    assert_eq!(model.land(train), Ok(vec![part(1, 11)]));
    assert_eq!(model.land(train), Err(Refusal::TrainMissing));
}

#[test]
fn unsafe_evidence_never_publishes_a_go_row() {
    let (mut model, good) = pushed();
    for verdict in [
        SuiteVerdict::MissingWindows,
        SuiteVerdict::IncompleteShards,
        SuiteVerdict::Red,
    ] {
        let mut bad = good;
        bad.suite.verdict = verdict;
        assert_eq!(model.publish_go(bad), Err(Refusal::Suite(verdict)));
        assert_eq!(model.land(good.replay), Err(Refusal::GoMissing));
    }

    let mut bad = good;
    bad.delta_seat = 1;
    assert_eq!(model.publish_go(bad), Err(Refusal::DeltaMissing));
    bad = good;
    bad.suite.binding.tree += 1;
    assert_eq!(model.publish_go(bad), Err(Refusal::SuiteUnbound));
    bad = good;
    bad.replay.manifest += 1;
    assert_eq!(model.publish_go(bad), Err(Refusal::ReplayUnbound));
}

#[test]
fn a_run_cannot_be_reassigned_to_a_different_part_or_delta() {
    let (mut model, good) = pushed();
    let new = part(2, 30);
    model.register(new, None);
    assert_eq!(model.accept_part(new, 1), Err(Refusal::SeatOwned));
    assert_eq!(model.accept_part(new, 2), Err(Refusal::SeatOwned));
    assert_eq!(model.accept_delta(good.replay, 1), Err(Refusal::SeatOwned));
    assert_eq!(model.accept_delta(good.replay, 2), Ok(()));
}

#[test]
fn closure_requires_exact_reviewed_heads_and_preserves_stack_order() {
    let mut model = Model::new(main_run(1, 10, true));
    let parent = part(1, 11);
    let child = part(2, 12);
    let moved = part(1, 13);
    ready(&mut model, child, Some(parent), 2);
    ready(&mut model, parent, None, 1);
    model.register(moved, None);

    assert_eq!(model.accept_part(parent, 3), Err(Refusal::PartMoved));
    assert_eq!(model.freeze(1, 4), Err(Refusal::NoEligibleParts));
    ready(&mut model, moved, None, 3);
    assert_eq!(model.freeze(1, 4).unwrap(), vec![moved]);
}

#[test]
fn late_arrivals_stay_out_of_a_frozen_train_and_enter_the_next_one() {
    let (mut model, evidence) = pushed();
    let later = part(2, 30);
    ready(&mut model, later, Some(part(1, 11)), 3);
    assert_eq!(model.freeze(2, 4), Err(Refusal::TrainActive));
    model.publish_go(evidence).unwrap();
    assert_eq!(model.land(evidence.replay).unwrap(), vec![part(1, 11)]);
    assert_eq!(model.freeze(2, 4), Err(Refusal::MainNotGreen));
    model.observe_main(main_run(2, 20, true));
    assert_eq!(model.freeze(2, 4).unwrap(), vec![later]);
}

#[test]
fn cutoff_releases_the_frozen_selection_and_late_push_cannot_reclaim_it() {
    let mut model = Model::new(main_run(1, 10, true));
    let first = part(1, 11);
    let later = part(2, 12);
    ready(&mut model, first, None, 1);
    model.freeze(1, 4).unwrap();
    ready(&mut model, later, None, 2);
    model.expire_unpushed(1).unwrap();
    assert_eq!(model.freeze(2, 4).unwrap(), vec![first, later]);
    assert_eq!(model.push(binding(1, 10, 20)), Err(Refusal::TrainMismatch));
    assert_eq!(model.expire_unpushed(1), Err(Refusal::TrainMismatch));
    model.push(binding(2, 10, 30)).unwrap();
    assert_eq!(model.expire_unpushed(2), Err(Refusal::AlreadyPushed));
}

#[test]
fn merge_rechecks_moved_head_stale_base_and_latest_main_after_publication() {
    let (model, evidence) = pushed();
    let train = evidence.replay;

    let mut moved = model.clone();
    moved.publish_go(evidence).unwrap();
    moved.observe_train_head(train.train, 21).unwrap();
    assert_eq!(moved.land(train), Err(Refusal::HeadMoved));

    let mut stale = model.clone();
    stale.publish_go(evidence).unwrap();
    stale.advance_main(10, 99).unwrap();
    stale.observe_main(main_run(2, 99, true));
    assert_eq!(stale.land(train), Err(Refusal::StaleBase));

    let mut red = model;
    red.publish_go(evidence).unwrap();
    red.observe_main(main_run(2, 10, false));
    red.observe_main(main_run(1, 10, true));
    assert_eq!(red.publish_go(evidence), Err(Refusal::MainNotGreen));
    assert_eq!(red.land(train), Err(Refusal::MainNotGreen));
    red.observe_main(main_run(3, 10, true));
    assert_eq!(red.land(train), Err(Refusal::GoStale));
    red.publish_go(evidence).unwrap();
    assert!(red.land(train).is_ok());
}

#[test]
fn a_new_attempt_invalidates_old_suite_evidence_and_the_published_row() {
    let (mut model, mut evidence) = pushed();
    let train = evidence.replay;
    model.publish_go(evidence).unwrap();
    model.observe_attempt(train, attempt(1, 2)).unwrap();
    model.observe_attempt(train, attempt(1, 1)).unwrap();
    assert_eq!(model.land(train), Err(Refusal::GoStale));
    assert_eq!(model.publish_go(evidence), Err(Refusal::AttemptStale));
    evidence.suite.attempt = attempt(1, 2);
    model.publish_go(evidence).unwrap();
    assert!(model.land(train).is_ok());
}

#[test]
fn cap_takes_a_parent_prefix_even_if_the_child_arrived_first() {
    let mut model = Model::new(main_run(1, 10, true));
    let parent = part(1, 11);
    let child = part(2, 12);
    ready(&mut model, child, Some(parent), 2);
    ready(&mut model, parent, None, 1);
    assert_eq!(model.freeze(1, 1).unwrap(), vec![parent]);
    model.expire_unpushed(1).unwrap();
    assert_eq!(model.freeze(2, 2).unwrap(), vec![parent, child]);
}

#[test]
fn a_part_move_after_freeze_requires_a_new_train() {
    let (mut model, evidence) = pushed();
    let train = evidence.replay;
    model.publish_go(evidence).unwrap();
    let newer = part(1, 31);
    ready(&mut model, newer, None, 3);
    assert_eq!(model.land(train), Err(Refusal::PartMoved));
    model.abandon(1).unwrap();
    assert_eq!(model.freeze(2, 4).unwrap(), vec![newer]);
}

#[test]
fn an_old_main_run_cannot_rewind_or_authorize_the_landed_tip() {
    let (mut model, evidence) = pushed();
    model.publish_go(evidence).unwrap();
    model.land(evidence.replay).unwrap();
    ready(&mut model, part(2, 30), None, 3);
    model.observe_main(main_run(2, 10, true));
    assert_eq!(model.freeze(2, 4), Err(Refusal::MainNotGreen));
    model.observe_main(main_run(3, 20, true));
    assert_eq!(model.freeze(2, 4).unwrap(), vec![part(2, 30)]);
}

#[test]
fn publication_consumption_and_invalidation_interleavings() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Event {
        Publish,
        Land,
        RedMain,
        NewAttempt,
        Arrival,
    }
    use Event::*;

    fn permutations(events: &mut [Event], next: usize, check: &mut impl FnMut(&[Event])) {
        if next == events.len() {
            check(events);
            return;
        }
        for i in next..events.len() {
            events.swap(i, next);
            permutations(events, next + 1, check);
            events.swap(i, next);
        }
    }

    let late = part(2, 30);
    let mut checked = 0;
    permutations(
        &mut [Publish, Land, RedMain, NewAttempt, Arrival],
        0,
        &mut |events| {
            let (mut model, evidence) = pushed();
            let train = evidence.replay;
            let mut published = false;
            let mut landed = false;
            for event in events {
                match event {
                    Publish => published = model.publish_go(evidence).is_ok(),
                    Land => {
                        let result = model.land(train);
                        landed = result.is_ok();
                        if let Ok(parts) = result {
                            assert_eq!(parts, vec![part(1, 11)]);
                        }
                    }
                    RedMain => model.observe_main(main_run(2, 10, false)),
                    NewAttempt if !landed => {
                        model.observe_attempt(train, attempt(1, 2)).unwrap();
                    }
                    NewAttempt => {}
                    Arrival => ready(&mut model, late, None, 3),
                }
            }
            let position = |event| events.iter().position(|&entry| entry == event).unwrap();
            assert_eq!(
                published,
                position(Publish) < position(RedMain) && position(Publish) < position(NewAttempt),
                "{events:?}",
            );
            assert_eq!(
                landed,
                position(Publish) < position(Land)
                    && position(Land) < position(RedMain)
                    && position(Land) < position(NewAttempt),
                "{events:?}",
            );
            checked += 1;
        },
    );
    assert_eq!(checked, 120);
}

#[test]
fn a_stale_or_red_base_cannot_push_a_frozen_train() {
    let mut model = Model::new(main_run(1, 10, true));
    ready(&mut model, part(1, 11), None, 1);
    model.freeze(1, 4).unwrap();
    let train = binding(1, 10, 20);
    model.observe_main(main_run(2, 10, false));
    assert_eq!(model.push(train), Err(Refusal::MainNotGreen));

    model.advance_main(10, 99).unwrap();
    model.observe_main(main_run(3, 99, true));
    assert_eq!(model.push(train), Err(Refusal::StaleBase));
    model.expire_unpushed(1).unwrap();
    assert_eq!(model.freeze(2, 4).unwrap(), vec![part(1, 11)]);
}

#[test]
fn a_stale_replay_or_delta_from_an_earlier_train_has_no_authority() {
    let (mut model, previous) = pushed();
    model.abandon(1).unwrap();
    model.freeze(2, 4).unwrap();
    let train = binding(2, 10, 20);
    model.push(train).unwrap();
    model.observe_attempt(train, attempt(2, 1)).unwrap();

    assert_eq!(model.publish_go(previous), Err(Refusal::TrainMismatch));
    let rebound = Evidence {
        replay: train,
        suite: SuiteReceipt {
            binding: train,
            attempt: attempt(2, 1),
            verdict: SuiteVerdict::FullGreen,
        },
        delta_seat: previous.delta_seat,
    };
    assert_eq!(model.publish_go(rebound), Err(Refusal::DeltaMissing));
    assert_eq!(model.accept_delta(train, 2), Err(Refusal::SeatOwned));
}

#[test]
fn verified_host_receipt_keeps_its_head_and_tree_in_the_train_binding() {
    let (mut model, mut evidence) = pushed();
    let train = evidence.replay;

    // The B2 verifier supplies head and tree. The admitted train supplies the
    // rest of the binding and independently associates the job with an attempt.
    for (head, tree) in [(train.head + 1, train.tree), (train.head, train.tree + 1)] {
        evidence.suite.binding = Binding {
            head,
            tree,
            ..train
        };
        assert_eq!(model.publish_go(evidence), Err(Refusal::SuiteUnbound));
        assert_eq!(model.land(train), Err(Refusal::GoMissing));
    }

    evidence.suite.binding = train;
    assert_eq!(model.publish_go(evidence).unwrap().binding(), train);
}

#[test]
fn red_main_preserves_selection_and_withholds_the_landed_rollout_revision() {
    let mut model = Model::new(main_run(2, 10, false));
    let parent = part(1, 11);
    let child = part(2, 12);
    ready(&mut model, child, Some(parent), 2);
    ready(&mut model, parent, None, 1);
    model.register(part(3, 13), None);
    model.observe_main(main_run(1, 10, true));
    assert_eq!(model.freeze(1, 2), Err(Refusal::MainNotGreen));

    model.observe_main(main_run(3, 10, true));
    assert_eq!(model.freeze(1, 2), Ok(vec![parent, child]));
    let train = binding(1, 10, 20);
    let current = attempt(4, 1);
    model.push(train).unwrap();
    model.observe_attempt(train, current).unwrap();
    model.accept_delta(train, 3).unwrap();
    let evidence = Evidence {
        replay: train,
        suite: SuiteReceipt {
            binding: train,
            attempt: current,
            verdict: SuiteVerdict::FullGreen,
        },
        delta_seat: 3,
    };
    model.publish_go(evidence).unwrap();

    // The fast-forward fixture hands B6 its landed revision after settlement.
    let settle = |model: &mut Model| model.land(train).map(|parts| (train.head, parts));
    model.observe_main(main_run(4, 10, false));
    assert_eq!(settle(&mut model), Err(Refusal::MainNotGreen));
    model.observe_main(main_run(5, 10, true));
    assert_eq!(settle(&mut model), Err(Refusal::GoStale));
    model.publish_go(evidence).unwrap();
    assert_eq!(settle(&mut model), Ok((train.head, vec![parent, child])));
}
