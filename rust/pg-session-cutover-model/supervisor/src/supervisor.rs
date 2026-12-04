use std::collections::BTreeSet;

use pg_session_cutover_model::{self as cutover, Event, Life, Mode, Model, Params};
use serde::Deserialize;

use crate::follow_up::{Beat, FollowUpState, Occurrence, Occurrences};
use crate::waiter::{ReceiptState, Wait, WaitReceipt};

/// The owner generation doubles as the fencing token for this role.
pub type Generation = u64;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Input {
    Shadow,
    Active,
    GrantGo,
    RevokeGo,
    Rollback,
    Advance {
        at: u64,
    },
    Pass,
    Occur {
        event: u8,
    },
    Detect {
        event: u8,
    },
    TurnStarted {
        owner: Generation,
    },
    TurnEnded {
        owner: Generation,
    },
    Receive {
        owner: Generation,
    },
    WakeLost {
        owner: Generation,
    },
    FollowUp {
        owner: Generation,
        job: String,
        at: u64,
    },
    CancelFollowUp {
        owner: Generation,
        job: String,
        at: u64,
    },
    Beat {
        owner: Generation,
        beat: Beat,
        at: u64,
    },
    WindowEnd,
    ArmCron {
        owner: Generation,
    },
    DisarmCron {
        owner: Generation,
    },
    StopHook {
        owner: Generation,
        job: String,
    },
    WaitDied {
        owner: Generation,
        attempt: u64,
    },
    WaitReceipt {
        owner: Generation,
        attempt: u64,
        job: String,
    },
    Recycle {
        owner: Generation,
        slot: u64,
    },
    Quiesced {
        owner: Generation,
        slot: u64,
    },
    Adopt {
        owner: Generation,
        slot: u64,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Denial {
    Scope,
    Owner,
    Job,
    Slot,
    Quiescence,
    Waiter,
    Time,
    RoleMode,
    Exhausted,
    Transition,
    Deadline,
    Overdue,
    Occurrence,
    Cron,
}

impl From<cutover::Denied> for Denial {
    fn from(reason: cutover::Denied) -> Self {
        match reason {
            cutover::Denied::Guard => Self::Transition,
            cutover::Denied::Deadline => Self::Deadline,
            cutover::Denied::Overdue => Self::Overdue,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Recycle {
    pub slot: u64,
    pub quiesced: bool,
}

/// Active eligibility is configured separately from an input that grants GO.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum RolePolicy {
    #[default]
    ShadowOnly,
    ExplicitGo,
}

/// One reducer per role, with the S1 model owning urgent timing and wake state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Supervisor {
    pub(crate) role: String,
    jobs: BTreeSet<String>,
    policy: RolePolicy,
    pub(crate) model: Model,
    pub(crate) event_count: usize,
    pub(crate) now: u64,
    pub(crate) owner: Generation,
    pub(crate) recycle: Option<Recycle>,
    pub(crate) wait: Option<Wait>,
    pub(crate) last_receipt: Option<WaitReceipt>,
    pub(crate) occurrences: Occurrences,
    cron_armed: bool,
    pub(crate) next_attempt: u64,
}

impl Supervisor {
    /// Construct an off role with generation one and an explicit job scope.
    pub fn new(
        role: String,
        jobs: impl IntoIterator<Item = String>,
        params: Params,
    ) -> Result<Self, cutover::ParamError> {
        Self::new_with_policy(role, jobs, params, RolePolicy::ShadowOnly)
    }

    /// Construct an off role for synthetic evaluation with an explicit policy.
    pub fn new_with_policy(
        role: String,
        jobs: impl IntoIterator<Item = String>,
        params: Params,
        policy: RolePolicy,
    ) -> Result<Self, cutover::ParamError> {
        let event_count = params.events.len();
        Ok(Self {
            role,
            jobs: jobs.into_iter().collect(),
            policy,
            model: Model::new_supervised(params)?,
            event_count,
            now: 0,
            owner: 1,
            recycle: None,
            wait: None,
            last_receipt: None,
            occurrences: Occurrences::default(),
            cron_armed: false,
            next_attempt: 1,
        })
    }

    /// Apply an input atomically, scoped to this role before any transition.
    pub fn apply(&mut self, role: &str, input: Input) -> Result<(), Denial> {
        check(role == self.role, Denial::Scope)?;
        let mut next = self.clone();
        next.step(input)?;
        *self = next;
        Ok(())
    }

    fn step(&mut self, input: Input) -> Result<(), Denial> {
        match input {
            Input::Active => {
                self.require_active_policy()?;
                check(!self.cron_armed, Denial::Cron)?;
                self.model.apply(Event::Activate)?;
            }
            Input::GrantGo => {
                self.require_active_policy()?;
                self.model.apply(Event::GrantGo)?;
            }
            Input::RevokeGo => {
                let was_active = self.model.mode() == Mode::Active;
                self.model.apply(Event::RevokeGo)?;
                if was_active {
                    self.retire_wait();
                    self.occurrences.change_queued(FollowUpState::Scheduled);
                }
            }
            Input::Shadow => self.model.apply(Event::Shadow)?,
            Input::Rollback => {
                self.model.apply(Event::Rollback)?;
                self.retire_wait();
                self.occurrences.change_queued(FollowUpState::Scheduled);
            }
            Input::Advance { at } => self.advance(at)?,
            Input::Pass => self.pass()?,
            Input::Occur { event } => self.model.apply(Event::Occur(event))?,
            Input::Detect { event } => self.model.apply(Event::Detect(event))?,
            Input::TurnStarted { owner } => {
                self.live_owner(owner)?;
                self.model.apply(Event::BeginTurn)?;
            }
            Input::TurnEnded { owner } => {
                self.live_owner(owner)?;
                self.model.apply(Event::EndTurn)?;
            }
            Input::Receive { owner } => {
                self.live_owner(owner)?;
                let begin = self.model.life() == Life::Idle;
                if begin {
                    self.model.apply(Event::BeginTurn)?;
                }
                self.model.apply(Event::Receive)?;
                if begin {
                    self.model.apply(Event::EndTurn)?;
                }
                if let Some(receipt) = self.last_receipt.as_mut().filter(|r| r.queued_for(owner)) {
                    receipt.state = ReceiptState::Delivered;
                }
                self.occurrences.change_queued(FollowUpState::Received);
            }
            Input::WakeLost { owner } => {
                self.live_owner(owner)?;
                self.model.apply(Event::WakeLost)?;
            }
            Input::FollowUp { owner, job, at } => {
                self.live_owner(owner)?;
                self.wait_job(&job)?;
                self.occurrences
                    .schedule(Occurrence::FollowUp(job, at), self.now)?;
            }
            Input::CancelFollowUp { owner, job, at } => {
                self.live_owner(owner)?;
                self.wait_job(&job)?;
                self.occurrences.cancel(Occurrence::FollowUp(job, at))?;
            }
            Input::Beat { owner, beat, at } => {
                self.live_owner(owner)?;
                self.observes_wait()?;
                self.occurrences
                    .schedule(Occurrence::Beat(beat, at), self.now)?;
            }
            Input::WindowEnd => self.window_end()?,
            Input::ArmCron { owner } => {
                self.live_owner(owner)?;
                check(self.model.mode() != Mode::Active, Denial::Cron)?;
                self.cron_armed = true;
            }
            Input::DisarmCron { owner } => {
                self.live_owner(owner)?;
                self.cron_armed = false;
            }
            Input::StopHook { owner, job } => self.stop_hook(owner, job)?,
            Input::WaitDied { owner, attempt } => {
                self.live_owner(owner)?;
                let now = self.now;
                self.armed_wait(attempt)?.died_at = Some(now);
            }
            Input::WaitReceipt {
                owner,
                attempt,
                job,
            } => self.receive_wait(owner, attempt, job)?,
            Input::Recycle { owner, slot } => {
                self.live_owner(owner)?;
                check(self.recycle.is_none() && slot > 0, Denial::Slot)?;
                self.recycle = Some(Recycle {
                    slot,
                    quiesced: false,
                });
            }
            Input::Quiesced { owner, slot } => {
                self.live_owner(owner)?;
                self.reserved_slot(slot)?;
                self.model.apply(Event::Crash)?;
                self.retire_wait();
                self.occurrences.change_queued(FollowUpState::Scheduled);
                self.cron_armed = false;
                self.recycle = Some(Recycle {
                    slot,
                    quiesced: true,
                });
            }
            Input::Adopt { owner, slot } => {
                check(owner == self.owner, Denial::Owner)?;
                check(self.reserved_slot(slot)?.quiesced, Denial::Quiescence)?;
                self.owner = self.owner.checked_add(1).ok_or(Denial::Exhausted)?;
                self.model.apply(Event::AdoptStopped)?;
                self.recycle = None;
            }
        }
        Ok(())
    }

    pub(crate) fn live_owner(&self, owner: Generation) -> Result<(), Denial> {
        check(owner == self.owner, Denial::Owner)?;
        check(self.model.life() != Life::Stopped, Denial::Quiescence)
    }

    fn reserved_slot(&self, slot: u64) -> Result<Recycle, Denial> {
        self.recycle.filter(|r| r.slot == slot).ok_or(Denial::Slot)
    }

    fn advance(&mut self, at: u64) -> Result<(), Denial> {
        let elapsed = at.checked_sub(self.now).ok_or(Denial::Time)?;
        let tick = u64::from(cutover::TICK_SECS);
        check(
            elapsed % tick == 0 && elapsed / tick <= u64::from(cutover::MAX_TICKS),
            Denial::Time,
        )?;
        if let Some(died_at) = self.wait.as_ref().and_then(|wait| wait.died_at) {
            check(
                at - died_at <= u64::from(self.model.supervisor_secs()),
                Denial::Deadline,
            )?;
        }
        for _ in 0..elapsed / tick {
            self.model.apply(Event::Tick)?;
        }
        self.now = at;
        Ok(())
    }

    fn pass(&mut self) -> Result<(), Denial> {
        if self.model.mode() != Mode::Off && self.model.life() != Life::Stopped {
            self.service_waits()?;
        }
        self.model.apply(Event::Supervise)?;
        Ok(())
    }

    fn service_waits(&mut self) -> Result<(), Denial> {
        if let Some(wait) = self.wait.as_ref().filter(|wait| wait.died_at.is_some()) {
            self.arm(wait.job.clone())?;
        }
        if self.model.life() == Life::Idle
            && !self.model.wake_pending()
            && (self.occurrences.queued().next().is_some()
                || self
                    .last_receipt
                    .as_ref()
                    .is_some_and(|r| r.queued_for(self.owner)))
        {
            self.model.apply(Event::Signal)?;
        }
        Ok(())
    }

    pub(crate) fn observes_wait(&self) -> Result<(), Denial> {
        check(self.model.mode() != Mode::Off, Denial::RoleMode)
    }

    pub(crate) fn wait_job(&self, job: &str) -> Result<(), Denial> {
        self.observes_wait()?;
        check(self.jobs.contains(job), Denial::Job)
    }

    fn require_active_policy(&self) -> Result<(), Denial> {
        check(self.policy == RolePolicy::ExplicitGo, Denial::RoleMode)
    }
}

pub(crate) fn check(ok: bool, denial: Denial) -> Result<(), Denial> {
    ok.then_some(()).ok_or(denial)
}
