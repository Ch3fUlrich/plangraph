//! Runs the per-batch step list of the batch step contract (`pg_worker_core::batch_steps`).
//!
//! The runner owns the order: claim, worktree, write, then fast checks and review with fix
//! rounds until a review accepts, then push, CI class and train join. Every attempt of every
//! step becomes one contract row (`StepAttempt`) that is validated by the contract itself
//! before it is recorded, so a stage row exists per step and the list can be resumed.
//! What a step does is behind `StepActions`; deterministic and agent steps use one seam.

use pg_worker_core::batch_steps::{
    BatchSteps, ResultOf, ReviewOutcome, ReviewRouteCause, Stage, Step, StepAttempt,
};

#[path = "step_runner_state.rs"]
mod state;
use state::State;

#[path = "step_runner_ports.rs"]
mod ports;
pub use ports::{StageSink, StepActions};

/// What the batch starts from. All of it is data from the caller.
#[derive(Clone, Debug)]
pub struct Inputs {
    pub repo: String,
    pub batch_key: String,
    pub items: Vec<String>,
    pub base: String,
    pub brief: String,
}

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Attempts of one step before the batch stops.
    pub attempts: u32,
    /// Review rounds that may end in a fix (the writer round cap).
    pub fix_rounds: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            attempts: 2,
            fix_rounds: 8,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Joined {
        train: String,
        manifest: String,
    },
    /// CI classified the head red; the autofix item decides what follows.
    CiRed {
        head: String,
        pr: u64,
    },
    Failed {
        step: &'static str,
        step_index: usize,
        reason: String,
    },
    /// The checked head remains on its review step for an explicit restart.
    ReviewDeferred {
        head: String,
        stamp: String,
        step_index: usize,
        attempt: u32,
        cause: ReviewRouteCause,
    },
    FixRoundsExhausted {
        rounds: u32,
    },
    /// The sink could not keep the list; resuming would lose the rows after the last save.
    NotSaved {
        step_index: usize,
        reason: String,
    },
    /// An action returned output the contract refuses; nothing was recorded for it.
    Invalid {
        step: &'static str,
        step_index: usize,
        reason: String,
    },
}

/// Wraps an action result; the contract refuses a failed attempt without a reason.
fn wrap<T>(result: Result<T, String>) -> ResultOf<T> {
    match result {
        Ok(output) => ResultOf::Completed { output },
        Err(reason) if reason.trim().is_empty() => ResultOf::Failed {
            reason: "step failed without a reason".into(),
        },
        Err(reason) => ResultOf::Failed { reason },
    }
}

/// The step type name, also the key of its stage row.
pub fn step_name(step: &Step) -> &'static str {
    match step {
        Step::Claim { .. } => "claim",
        Step::Worktree { .. } => "worktree",
        Step::Write { .. } => "write",
        Step::FastChecks { .. } => "fast_checks",
        Step::Review { .. } => "review",
        Step::Fix { .. } => "fix",
        Step::Push { .. } => "push",
        Step::CiClass { .. } => "ci_class",
        Step::TrainJoin { .. } => "train_join",
    }
}

fn failure(step: &Step) -> Option<&str> {
    macro_rules! failed {
        ($result:expr) => {
            match $result {
                ResultOf::Failed { reason } => Some(reason.as_str()),
                ResultOf::Completed { .. } => None,
            }
        };
    }
    match step {
        Step::Claim { result, .. } => failed!(result),
        Step::Worktree { result, .. } => failed!(result),
        Step::Write { result, .. } => failed!(result),
        Step::FastChecks { result, .. } => failed!(result),
        Step::Review { result, .. } => failed!(result),
        Step::Fix { result, .. } => failed!(result),
        Step::Push { result, .. } => failed!(result),
        Step::CiClass { result, .. } => failed!(result),
        Step::TrainJoin { result, .. } => failed!(result),
    }
}

/// Where the list stands: the state, and the step index and attempt the next row gets.
struct Progress {
    state: State,
    index: usize,
    attempt: u32,
    failed_attempts: u32,
    fix_rounds: u32,
}

impl Progress {
    /// Move on after a recorded step, or count one more attempt; true when it moved on.
    fn advance(&mut self, step: &Step) -> bool {
        let Some(next) = self.state.after(step) else {
            self.attempt += 1;
            if step.review_deferral().is_none() {
                self.failed_attempts += 1;
            }
            return false;
        };
        if matches!(next, State::Fix { .. }) {
            self.fix_rounds += 1;
        }
        self.state = next;
        self.index += 1;
        self.attempt = 1;
        self.failed_attempts = 0;
        true
    }
}

pub struct Runner {
    inputs: Inputs,
    limits: Limits,
    steps: BatchSteps,
    progress: Progress,
    last_end: i64,
}

impl Runner {
    pub fn new(inputs: Inputs, limits: Limits) -> Self {
        let steps = BatchSteps {
            version: 1,
            repo: inputs.repo.clone(),
            batch_key: inputs.batch_key.clone(),
            rows: Vec::new(),
        };
        Self::resume(inputs, limits, steps).expect("an empty step list is valid")
    }

    /// Continue from a recorded prefix. The contract validates it and the same transition
    /// function replays it, so a resumed batch is in the state a live one would be in.
    /// Inputs already recorded in the prefix must match the caller's inputs.
    pub fn resume(inputs: Inputs, limits: Limits, steps: BatchSteps) -> Result<Self, String> {
        steps.validate()?;
        if steps.repo != inputs.repo || steps.batch_key != inputs.batch_key {
            return Err("recorded steps belong to another repo or batch".into());
        }
        let mut progress = Progress {
            state: State::Claim,
            index: 0,
            attempt: 1,
            failed_attempts: 0,
            fix_rounds: 0,
        };
        let mut last_end = i64::MIN;
        for row in &steps.rows {
            let mismatch = match &row.step {
                Step::Claim { items, .. } if items != &inputs.items => Some("items"),
                Step::Worktree { base, .. } if base != &inputs.base => Some("base"),
                Step::Write { brief, .. } if brief != &inputs.brief => Some("brief"),
                _ => None,
            };
            if let Some(field) = mismatch {
                return Err(format!(
                    "recorded step {} has different {field}",
                    row.stage.step_index
                ));
            }
            last_end = row.stage.ended_at_ms;
            progress.advance(&row.step);
        }
        Ok(Self {
            inputs,
            limits,
            steps,
            progress,
            last_end,
        })
    }

    pub fn steps(&self) -> &BatchSteps {
        &self.steps
    }

    /// Reconstruct a settled deferred row only when it matches the pending review step.
    pub fn recover_review(
        &mut self,
        actions: &mut dyn StepActions,
        index: usize,
        attempt: u32,
        time: i64,
    ) -> Result<bool, String> {
        let State::Review { head, stamp, .. } = &self.progress.state else {
            return Ok(false);
        };
        if (index, attempt) != (self.progress.index, self.progress.attempt) {
            return Ok(false);
        }
        let Some(cause) =
            actions.recover_review_deferral(&self.steps, head, stamp, index, attempt)?
        else {
            return Ok(false);
        };
        let time = time.max(self.last_end);
        self.steps.rows.push(StepAttempt {
            stage: Stage {
                step_index: index,
                attempt,
                started_at_ms: time,
                ended_at_ms: time,
            },
            step: Step::Review {
                head: head.clone(),
                stamp: stamp.clone(),
                result: ResultOf::Completed {
                    output: ReviewOutcome::deferred(cause),
                },
            },
        });
        self.steps.validate()?;
        let step = &self.steps.rows.last().expect("recovered review").step;
        self.progress.advance(step);
        self.last_end = time;
        Ok(true)
    }

    /// Read the latest durable deferral for a recovery receipt.
    pub fn deferred_outcome(&self) -> Option<Outcome> {
        let row = self.steps.rows.last()?;
        let (head, stamp, cause) = row.step.review_deferral()?;
        Some(Outcome::ReviewDeferred {
            head: head.into(),
            stamp: stamp.into(),
            cause: cause.clone(),
            step_index: row.stage.step_index,
            attempt: row.stage.attempt,
        })
    }

    fn terminal(&self) -> Option<Outcome> {
        match &self.progress.state {
            State::Joined { train, manifest } => Some(Outcome::Joined {
                train: train.clone(),
                manifest: manifest.clone(),
            }),
            State::Red { head, pr } => Some(Outcome::CiRed {
                head: head.clone(),
                pr: *pr,
            }),
            State::Fix { .. } if self.progress.fix_rounds > self.limits.fix_rounds => {
                Some(Outcome::FixRoundsExhausted {
                    rounds: self.limits.fix_rounds,
                })
            }
            _ => None,
        }
    }

    /// Run the current step once and return it, inputs taken from the current state.
    fn attempt_step(
        &self,
        actions: &mut dyn StepActions,
        sink: &mut dyn StageSink,
    ) -> Result<Step, String> {
        macro_rules! attempt {
            ($name:literal, $action:expr) => {{
                sink.before_attempt($name, self.progress.index, self.progress.attempt)?;
                wrap($action)
            }};
        }
        let inputs = &self.inputs;
        Ok(match &self.progress.state {
            State::Claim => Step::Claim {
                items: inputs.items.clone(),
                result: attempt!("claim", actions.claim(&inputs.items)),
            },
            State::Worktree { claim } => Step::Worktree {
                claim: claim.clone(),
                base: inputs.base.clone(),
                result: attempt!("worktree", actions.worktree(claim, &inputs.base)),
            },
            State::Write { worktree } => Step::Write {
                worktree: worktree.clone(),
                brief: inputs.brief.clone(),
                result: attempt!("write", actions.write(worktree, &inputs.brief)),
            },
            State::FastChecks { head, .. } => Step::FastChecks {
                head: head.clone(),
                result: attempt!("fast_checks", actions.fast_checks(head)),
            },
            State::Review { head, stamp, .. } => Step::Review {
                head: head.clone(),
                stamp: stamp.clone(),
                result: attempt!(
                    "review",
                    actions.review_outcome(head, stamp, self.progress.index, self.progress.attempt)
                ),
            },
            State::Fix {
                head,
                session,
                review,
            } => Step::Fix {
                head: head.clone(),
                session: session.clone(),
                review: review.clone(),
                result: attempt!("fix", actions.fix(head, session, review)),
            },
            State::Push {
                head,
                stamp,
                review,
            } => {
                sink.before_attempt("push", self.progress.index, self.progress.attempt)?;
                Step::Push {
                    head: head.clone(),
                    stamp: stamp.clone(),
                    review: review.clone(),
                    result: wrap(actions.push_attempt(head, stamp, review, sink)?),
                }
            }
            State::CiClass { head, pr } => Step::CiClass {
                head: head.clone(),
                pr: *pr,
                result: attempt!("ci_class", actions.ci_class(head, *pr)),
            },
            State::TrainJoin {
                head,
                pr,
                run,
                attempt,
            } => Step::TrainJoin {
                head: head.clone(),
                pr: *pr,
                run: *run,
                attempt: *attempt,
                result: attempt!("train_join", actions.train_join(head, *pr, *run, *attempt)),
            },
            State::Joined { .. } | State::Red { .. } => unreachable!("terminal state"),
        })
    }

    /// Run the list to its end: a joined train, a red CI, or the step that stopped it.
    pub fn run(
        &mut self,
        actions: &mut dyn StepActions,
        sink: &mut dyn StageSink,
        clock: &mut dyn FnMut() -> i64,
    ) -> Outcome {
        loop {
            if let Some(outcome) = self.terminal() {
                return outcome;
            }
            let started = clock().max(self.last_end);
            let (index, attempt) = (self.progress.index, self.progress.attempt);
            let step = match self.attempt_step(actions, sink) {
                Ok(step) => step,
                Err(reason) => {
                    return Outcome::NotSaved {
                        step_index: index,
                        reason,
                    }
                }
            };
            let ended = clock().max(started);
            let row = match sink.settle_row(StepAttempt {
                step,
                stage: Stage {
                    step_index: index,
                    attempt,
                    started_at_ms: started,
                    ended_at_ms: ended,
                },
            }) {
                Ok(row) => row,
                Err(reason) => {
                    return Outcome::NotSaved {
                        step_index: index,
                        reason,
                    }
                }
            };
            let ended = row.stage.ended_at_ms;
            let name = step_name(&row.step);
            self.steps.rows.push(row);
            if let Err(reason) = self.steps.validate() {
                self.steps.rows.pop();
                return Outcome::Invalid {
                    step: name,
                    step_index: index,
                    reason,
                };
            }
            if let Err(reason) = sink.record(&self.steps) {
                return Outcome::NotSaved {
                    step_index: index,
                    reason,
                };
            }
            self.last_end = ended;
            let step = &self.steps.rows.last().expect("row just pushed").step;
            let reason = failure(step).unwrap_or_default().to_owned();
            let advanced = self.progress.advance(step);
            if let Some(outcome) = self.deferred_outcome() {
                return outcome;
            }
            if !advanced && self.progress.failed_attempts >= self.limits.attempts {
                return Outcome::Failed {
                    step: name,
                    step_index: index,
                    reason,
                };
            }
        }
    }
}
