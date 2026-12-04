use pg_session_cutover_model::{SUPERVISOR_TAKEOVER_BOUND_SECS, URGENT_BOUND_SECS};
use serde::Deserialize;

use crate::{
    Budget, Denial, FollowUpState, Input, Mode, ParamError, Params, ReceiptState, RolePolicy,
    Supervisor, UrgentClass,
};

pub const TRACE_VERSION: u32 = 1;

/// The v1 fixture starts one off role with a declared scope and ordered synthetic inputs.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Trace {
    pub version: u32,
    pub role: String,
    #[serde(default)]
    pub policy: RolePolicy,
    pub jobs: Vec<String>,
    pub steps: Vec<Step>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    #[serde(default)]
    pub scope: Option<String>,
    pub input: Input,
    #[serde(default)]
    pub expect: Expected,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Expected {
    pub denial: Option<Denial>,
    pub mode: Option<String>,
    pub now: Option<u64>,
    pub owner: Option<u64>,
    pub fence: Option<u64>,
    pub wake: Option<bool>,
    pub slot: Option<u64>,
    pub quiesced: Option<bool>,
    pub wait_attempt: Option<u64>,
    pub waiter_armed: Option<bool>,
    pub receipt_present: Option<bool>,
    pub receipt_owner: Option<u64>,
    pub receipt_attempt: Option<u64>,
    pub receipt_job: Option<String>,
    pub receipt_state: Option<String>,
    pub follow_up_at: Option<u64>,
    pub follow_up_received: Option<bool>,
    pub queued_occurrences: Option<usize>,
    pub urgent_event: Option<u8>,
    pub fallback: Option<bool>,
    pub fallback_at: Option<u16>,
    pub operator_at: Option<u16>,
    pub session_at: Option<u16>,
    pub urgent_received: Option<bool>,
}

#[derive(Debug, Eq, PartialEq)]
pub enum ReplayError {
    Version(u32),
    Config(ParamError),
    Step {
        index: usize,
        field: &'static str,
        expected: String,
        actual: String,
    },
    RefusalMutatedState(usize),
}

/// Replay against the same entry point used by a synthetic caller of the supervisor.
pub fn replay(trace: &Trace) -> Result<(), ReplayError> {
    if trace.version != TRACE_VERSION {
        return Err(ReplayError::Version(trace.version));
    }
    let mut params = Params::production(vec![UrgentClass::GoRow, UrgentClass::LeaseMargin]);
    params.budgets = [Budget {
        takeover_secs: SUPERVISOR_TAKEOVER_BOUND_SECS - params.supervisor_secs,
        alarm_secs: URGENT_BOUND_SECS,
        bound_secs: URGENT_BOUND_SECS,
    }; 6];
    let mut supervisor =
        Supervisor::new_with_policy(trace.role.clone(), trace.jobs.clone(), params, trace.policy)
            .map_err(ReplayError::Config)?;

    for (index, step) in trace.steps.iter().enumerate() {
        let before = supervisor.clone();
        let denial = supervisor
            .apply(
                step.scope.as_deref().unwrap_or(&trace.role),
                step.input.clone(),
            )
            .err();
        compare(index, "denial", step.expect.denial, denial)?;
        if denial.is_some() && supervisor != before {
            return Err(ReplayError::RefusalMutatedState(index));
        }
        step.expect.check(index, &supervisor, trace)?;
    }
    Ok(())
}

impl Expected {
    fn check(
        &self,
        index: usize,
        supervisor: &Supervisor,
        trace: &Trace,
    ) -> Result<(), ReplayError> {
        let view = supervisor
            .projection(&trace.role)
            .expect("fixture owns role");
        let mode = match view.mode {
            Mode::Off => "off",
            Mode::Shadow => "shadow",
            Mode::Active => "active",
        };
        let follow_up = trace.jobs.first().and_then(|job| view.follow_ups.get(job));
        let urgent = self
            .urgent_event
            .and_then(|id| supervisor.urgent(&trace.role, id));

        macro_rules! expect {
            ($field:ident, $actual:expr) => {
                if self.$field.is_some() {
                    compare(
                        index,
                        stringify!($field),
                        self.$field.as_ref(),
                        $actual.as_ref(),
                    )?;
                }
            };
        }

        expect!(mode, Some(mode.to_owned()));
        expect!(now, Some(view.now));
        expect!(owner, Some(view.owner));
        expect!(fence, Some(view.fence()));
        expect!(wake, Some(view.wake_pending));
        expect!(slot, view.adoption.as_ref().map(|slot| slot.slot));
        expect!(quiesced, view.adoption.as_ref().map(|slot| slot.quiesced));
        expect!(wait_attempt, view.waiter.as_ref().map(|wait| wait.attempt));
        expect!(
            waiter_armed,
            Some(view.waiter.is_some_and(|w| w.died_at.is_none()))
        );
        // A canceled predecessor and a delivered successor can name the same job.
        let receipt = view.last_receipt;
        expect!(receipt_present, Some(receipt.is_some()));
        expect!(receipt_owner, receipt.map(|receipt| receipt.owner));
        expect!(receipt_attempt, receipt.map(|receipt| receipt.attempt));
        expect!(receipt_job, receipt.map(|receipt| receipt.job.clone()));
        expect!(
            receipt_state,
            receipt.map(|receipt| match receipt.state {
                ReceiptState::Queued => "queued".to_owned(),
                ReceiptState::Delivered => "delivered".to_owned(),
                ReceiptState::Canceled => "canceled".to_owned(),
            })
        );
        expect!(follow_up_at, follow_up.map(|f| f.at));
        expect!(queued_occurrences, Some(view.queued_occurrences.len()));
        expect!(
            follow_up_received,
            follow_up.map(|f| f.state == FollowUpState::Received)
        );
        expect!(
            fallback,
            urgent.as_ref().map(|evt| evt.fallback_at.is_some())
        );
        expect!(fallback_at, urgent.as_ref().and_then(|evt| evt.fallback_at));
        expect!(operator_at, urgent.as_ref().and_then(|evt| evt.operator_at));
        expect!(session_at, urgent.as_ref().and_then(|evt| evt.session_at));
        expect!(urgent_received, urgent.map(|evt| evt.session_at.is_some()));
        Ok(())
    }
}

fn compare<T: std::fmt::Debug + PartialEq>(
    index: usize,
    field: &'static str,
    expected: T,
    actual: T,
) -> Result<(), ReplayError> {
    if expected == actual {
        Ok(())
    } else {
        Err(ReplayError::Step {
            index,
            field,
            expected: format!("{expected:?}"),
            actual: format!("{actual:?}"),
        })
    }
}
