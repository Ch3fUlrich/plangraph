//! Ordered fleet rollout over an explicit backend. Unit installation stays in deploy-host.
#[path = "deploy_sequence_authority.rs"]
mod authority;
#[path = "deploy_sequence_checks.rs"]
mod checks;
#[path = "deploy_sequence_journal.rs"]
mod journal;
#[path = "deploy_sequence_landed.rs"]
mod landed;
#[cfg(all(test, unix))]
#[path = "deploy_sequence_tests.rs"]
mod tests;

use authority::{Authority, Scope};
use checks::{mutation, observe, pre, readback};
use journal::{Entry, Journal};
use landed::{valid_revision, Landing};
use serde::{Deserialize, Serialize};
use std::io::ErrorKind;
use std::path::Path;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Step {
    HoldTimers,
    Backups,
    VerifyMerge,
    FixHostSync,
    InstallController,
    InstallBuildHost,
    InstallWorkstation,
    MigrateSchema,
    TreeAndKeeper,
    SyncOtherHosts,
    HostSyncController,
    ReleaseTimers,
}

impl Step {
    pub const ALL: [Self; 12] = [
        Self::HoldTimers,
        Self::Backups,
        Self::VerifyMerge,
        Self::FixHostSync,
        Self::InstallController,
        Self::InstallBuildHost,
        Self::InstallWorkstation,
        Self::MigrateSchema,
        Self::TreeAndKeeper,
        Self::SyncOtherHosts,
        Self::HostSyncController,
        Self::ReleaseTimers,
    ];

    fn hosts(self) -> &'static [Host] {
        use Host::*;
        match self {
            Self::VerifyMerge
            | Self::InstallController
            | Self::MigrateSchema
            | Self::TreeAndKeeper
            | Self::HostSyncController => &[Controller],
            Self::InstallBuildHost => &[BuildHost],
            Self::InstallWorkstation => &[Workstation],
            Self::SyncOtherHosts => &[BuildHost, Workstation],
            _ => &Host::ALL,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Host {
    Controller,
    BuildHost,
    Workstation,
}

impl Host {
    const ALL: [Self; 3] = [Self::Controller, Self::BuildHost, Self::Workstation];
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Forward,
    Rollback,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Mode {
    #[default]
    DryRun,
    CheckOrder,
    Apply,
}

#[derive(Clone, Copy, Debug)]
pub struct Request {
    pub step: Step,
    pub mode: Mode,
    direction: Direction,
    resume: bool,
}

impl Request {
    pub fn new(step: Step) -> Self {
        Self {
            step,
            mode: Mode::DryRun,
            direction: Direction::Forward,
            resume: false,
        }
    }
    pub fn apply(step: Step) -> Self {
        Self {
            mode: Mode::Apply,
            ..Self::new(step)
        }
    }
    pub fn resume(step: Step) -> Self {
        Self {
            resume: true,
            ..Self::apply(step)
        }
    }
    pub fn rollback(step: Step) -> Self {
        Self {
            direction: Direction::Rollback,
            ..Self::apply(step)
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Pending,
    Started,
    Partial,
    Done,
}

#[derive(Debug)]
pub enum Fault {
    Refused(String),
    Failed(String),
    /// Transport did not establish the outcome. A mutation must never be replayed on this signal.
    Unknown(String),
    Locked,
    Journal(String),
}

impl Fault {
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::Refused(_) => 2,
            Self::Failed(_) | Self::Journal(_) => 1,
            Self::Unknown(_) => 75,
            Self::Locked => 64,
        }
    }
    fn journal(error: impl std::fmt::Display) -> Self {
        Self::Journal(error.to_string())
    }
}

#[derive(Debug)]
pub enum Outcome {
    Preview { order_refusal: Option<String> },
    OrderAccepted,
    Complete,
}

pub struct Status {
    pub other_revisions: Vec<String>,
    states: [State; Step::ALL.len()],
}

impl Status {
    pub fn state(&self, step: Step) -> State {
        self.states[step as usize]
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Context<'a> {
    pub revision: &'a str,
    /// Train identity used by receipts collected before the landing revision existed.
    pub train_revision: &'a str,
    pub step: Step,
    pub host: Host,
    pub hostname: &'a str,
    pub direction: Direction,
    /// First start of this operation, retained across resume attempts.
    pub since: i64,
}

#[derive(Clone, Copy)]
pub struct Schema {
    pub applied: u32,
    pub required: u32,
    pub constraints_verified: bool,
}

pub trait Backend {
    fn invariants(&mut self, context: Context<'_>) -> Result<(), Fault>;
    fn pre(&mut self, context: Context<'_>) -> Result<(), Fault>;
    /// False is a proven gap. An unavailable observation must return an error.
    fn readback(&mut self, context: Context<'_>) -> Result<bool, Fault>;
    fn mutate(&mut self, context: Context<'_>) -> Result<(), Fault>;
    /// Move to the exact restart tree. A rollback returns false when it can prove no restart is needed.
    fn prepare_tree(&mut self, context: Context<'_>) -> Result<bool, Fault>;
    /// Prove the current origin tip equals the landed revision for a host-sync start.
    fn exact_tip(&mut self, context: Context<'_>) -> Result<bool, Fault>;
    /// Return fresh applied schema evidence against the code selected for this direction.
    fn schema(&mut self, context: Context<'_>) -> Result<Schema, Fault>;
    /// Refuse low keeper memory before preparing a tree or attempting a restart.
    fn check_keeper_memory(&mut self, context: Context<'_>) -> Result<(), Fault>;
}

pub struct Sequence<'a> {
    path: &'a Path,
    revision: &'a str,
    clock: fn() -> i64,
    scope: Option<Scope<'a>>,
    token: Option<&'a Path>,
    authority: Authority<'a>,
    landing: Option<Landing<'a>>,
}

impl<'a> Sequence<'a> {
    pub fn new(path: &'a Path, revision: &'a str, clock: fn() -> i64) -> Self {
        Self {
            path,
            revision,
            clock,
            scope: None,
            token: None,
            authority: Authority::production(),
            landing: None,
        }
    }

    pub fn for_hosts(mut self, worktree: &'a Path, hosts: [&'a str; 3]) -> Self {
        self.scope = Some(Scope { worktree, hosts });
        self
    }

    /// Select an authorization record from the protected controller token directory.
    pub fn with_run_token(mut self, token: &'a Path) -> Self {
        self.token = Some(token);
        self
    }

    pub fn status(&self) -> Result<Status, Fault> {
        let journal = Journal::load(self.path)?;
        Ok(Status {
            states: Step::ALL.map(|step| journal.state(self.revision, step)),
            other_revisions: journal.other_revisions(self.revision),
        })
    }

    fn record(
        &self,
        journal: &mut Journal,
        request: Request,
        state: State,
        fault: Option<&Fault>,
    ) -> Result<(), Fault> {
        journal.record(
            self.path,
            Entry {
                revision: self.revision.to_owned(),
                landed_revision: self.landed_for(request.step).map(str::to_owned),
                step: request.step,
                direction: request.direction,
                state,
                at: (self.clock)(),
                reason: fault.map(|fault| format!("{fault:?}")),
            },
        )
    }

    pub fn execute(&self, backend: &mut impl Backend, request: Request) -> Result<Outcome, Fault> {
        if request.mode == Mode::Apply {
            let scope = self.scope.ok_or_else(|| {
                Fault::Refused("APPLY requires explicit host scope and a trusted run token".into())
            })?;
            scope.validate()?;
            self.authority.require(
                self.token,
                scope,
                self.step_revision(request.step),
                (self.clock)(),
            )?;
        }
        let _lock = crate::atomic::try_lock(self.path).map_err(|err| {
            if err.kind() == ErrorKind::WouldBlock {
                Fault::Locked
            } else {
                Fault::journal(err)
            }
        })?;
        if !valid_revision(self.revision) {
            return Err(Fault::Refused(
                "rollout needs a full lowercase landed SHA".into(),
            ));
        }
        let mut journal = Journal::load(self.path)?;
        self.check_landing(request.step)?;
        journal.check_landing(self.revision, request.step, self.landed_for(request.step))?;
        let order = journal.order(self.revision, request);
        let order_refusal = if request.mode == Mode::DryRun {
            order.err()
        } else {
            order.map_err(Fault::Refused)?;
            if request.mode == Mode::CheckOrder {
                return Ok(Outcome::OrderAccepted);
            }
            None
        };

        let scope = self
            .scope
            .ok_or_else(|| Fault::Refused("rollout requires explicit host scope".into()))?;
        scope.validate()?;
        let since = journal
            .since(self.revision, request.step, request.direction)
            .unwrap_or_else(self.clock);
        let context = |host| Context {
            revision: self.step_revision(request.step),
            train_revision: self.revision,
            step: request.step,
            direction: request.direction,
            host,
            hostname: scope.hosts[host as usize],
            since,
        };
        let hosts = request.step.hosts();
        let invariant_hosts = if request.direction == Direction::Forward {
            &Host::ALL
        } else {
            hosts
        };
        for &host in invariant_hosts {
            observe(|| backend.invariants(context(host)))?;
        }

        let retiring_schema =
            request.step == Step::MigrateSchema && request.direction == Direction::Rollback;
        let resume_rollback = request.direction == Direction::Rollback
            && journal
                .last(self.revision, request.step)
                .is_some_and(|entry| entry.direction == Direction::Rollback);
        let partial = journal.state(self.revision, request.step) == State::Partial;
        let reconcile =
            request.mode == Mode::Apply && (request.resume || resume_rollback || partial);
        let mut missing = Vec::new();
        for &host in hosts.iter().filter(|_| !retiring_schema) {
            if !reconcile || !readback(backend, context(host))? {
                missing.push(host);
            }
        }
        for &host in &missing {
            pre(backend, context(host))?;
        }
        if request.mode == Mode::DryRun {
            return Ok(Outcome::Preview { order_refusal });
        }

        let complete = if request.direction == Direction::Forward {
            State::Done
        } else {
            State::Pending
        };
        if missing.is_empty() {
            self.record(&mut journal, request, complete, None)?;
            return Ok(Outcome::Complete);
        }
        self.record(&mut journal, request, State::Started, None)?;
        let result = (|| {
            for &host in &missing {
                mutation(backend, context(host))?;
            }
            for &host in &missing {
                if !readback(backend, context(host))? {
                    return Err(Fault::Failed(format!("readback incomplete for {host:?}")));
                }
            }
            Ok(())
        })();
        let state = match &result {
            Ok(()) => complete,
            Err(Fault::Unknown(_)) => State::Started,
            Err(_) => State::Partial,
        };
        self.record(&mut journal, request, state, result.as_ref().err())?;
        result.map(|()| Outcome::Complete)
    }
}
