//! Successful transitions shared by live execution and replay.

use pg_worker_core::batch_steps::{Classification, ResultOf, ReviewOutcome, Step, Verdict};

#[derive(Debug)]
pub(super) enum State {
    Claim,
    Worktree {
        claim: String,
    },
    Write {
        worktree: String,
    },
    FastChecks {
        head: String,
        session: String,
    },
    Review {
        head: String,
        session: String,
        stamp: String,
    },
    Fix {
        head: String,
        session: String,
        review: String,
    },
    Push {
        head: String,
        stamp: String,
        review: String,
    },
    CiClass {
        head: String,
        pr: u64,
    },
    TrainJoin {
        head: String,
        pr: u64,
        run: u64,
        attempt: u32,
    },
    Joined {
        train: String,
        manifest: String,
    },
    Red {
        head: String,
        pr: u64,
    },
}

impl State {
    /// The state after a recorded step, or `None` when that attempt did not complete.
    pub(super) fn after(&self, step: &Step) -> Option<State> {
        use ResultOf::Completed;
        Some(match (self, step) {
            (
                State::Claim,
                Step::Claim {
                    result: Completed { output },
                    ..
                },
            ) => State::Worktree {
                claim: output.claim.clone(),
            },
            (
                State::Worktree { .. },
                Step::Worktree {
                    result: Completed { output },
                    ..
                },
            ) => State::Write {
                worktree: output.worktree.clone(),
            },
            (
                State::Write { .. },
                Step::Write {
                    result: Completed { output },
                    ..
                },
            ) => State::FastChecks {
                head: output.head.clone(),
                session: output.session.clone(),
            },
            (
                State::FastChecks { session, .. },
                Step::FastChecks {
                    head,
                    result: Completed { output },
                },
            ) => State::Review {
                head: head.clone(),
                session: session.clone(),
                stamp: output.stamp.clone(),
            },
            (
                State::Review { session, .. },
                Step::Review {
                    head,
                    stamp,
                    result:
                        Completed {
                            output: ReviewOutcome::Verdict(output),
                        },
                },
            ) => match output.verdict {
                Verdict::Accept => State::Push {
                    head: head.clone(),
                    stamp: stamp.clone(),
                    review: output.review.clone(),
                },
                Verdict::RequestChanges => State::Fix {
                    head: head.clone(),
                    session: session.clone(),
                    review: output.review.clone(),
                },
            },
            (
                State::Fix { session, .. },
                Step::Fix {
                    result: Completed { output },
                    ..
                },
            ) => State::FastChecks {
                head: output.head.clone(),
                session: session.clone(),
            },
            (
                State::Push { .. },
                Step::Push {
                    head,
                    result: Completed { output },
                    ..
                },
            ) => State::CiClass {
                head: head.clone(),
                pr: output.pr,
            },
            (
                State::CiClass { .. },
                Step::CiClass {
                    head,
                    pr,
                    result: Completed { output },
                },
            ) => match output.classification {
                Classification::Green => State::TrainJoin {
                    head: head.clone(),
                    pr: *pr,
                    run: output.run,
                    attempt: output.attempt,
                },
                Classification::Red => State::Red {
                    head: head.clone(),
                    pr: *pr,
                },
            },
            (
                State::TrainJoin { .. },
                Step::TrainJoin {
                    result: Completed { output },
                    ..
                },
            ) => State::Joined {
                train: output.train.clone(),
                manifest: output.manifest.clone(),
            },
            _ => return None,
        })
    }
}
