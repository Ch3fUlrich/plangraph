use std::collections::BTreeMap;

pub use pg_session_cutover_model::{
    Budget, Invariant, Life, Mode, ParamError, Params, Stage, UrgentClass,
};

use crate::{FollowUp, Generation, Occurrence, Supervisor, WaitReceipt};

/// Read-only input to B15. Records reflect the current owner and fence.
#[derive(Debug)]
pub struct Projection<'a> {
    pub role: &'a str,
    pub mode: Mode,
    pub now: u64,
    pub owner: Generation,
    pub life: Life,
    pub wake_pending: bool,
    pub urgent_violations: Vec<Invariant>,
    pub adoption: Option<AdoptionView>,
    pub waiter: Option<WaiterView<'a>>,
    pub last_receipt: Option<&'a WaitReceipt>,
    pub follow_ups: BTreeMap<String, FollowUp>,
    pub queued_occurrences: Vec<&'a Occurrence>,
}

impl Projection<'_> {
    /// Fences follow-up and receipt mutations at the current owner generation.
    pub fn fence(&self) -> Generation {
        self.owner
    }
}

#[derive(Debug)]
pub struct AdoptionView {
    pub slot: u64,
    pub quiesced: bool,
}

#[derive(Debug)]
pub struct WaiterView<'a> {
    pub job: &'a str,
    pub attempt: u64,
    pub armed_at: u64,
    pub died_at: Option<u64>,
}

#[derive(Debug)]
pub struct UrgentView {
    pub stage: Stage,
    pub age: u16,
    pub fallback_at: Option<u16>,
    pub operator_at: Option<u16>,
    pub session_at: Option<u16>,
}

impl Supervisor {
    /// Read current state for the requested role.
    pub fn projection(&self, role: &str) -> Option<Projection<'_>> {
        (role == self.role).then(|| Projection {
            role: &self.role,
            mode: self.model.mode(),
            now: self.now,
            owner: self.owner,
            life: self.model.life(),
            wake_pending: self.model.wake_pending(),
            urgent_violations: self.model.violations(),
            adoption: self.recycle.map(|r| AdoptionView {
                slot: r.slot,
                quiesced: r.quiesced,
            }),
            waiter: self.wait.as_ref().map(|w| WaiterView {
                job: &w.job,
                attempt: w.attempt,
                armed_at: w.armed_at,
                died_at: w.died_at,
            }),
            last_receipt: self.last_receipt.as_ref(),
            follow_ups: self.occurrences.follow_ups(),
            queued_occurrences: self.occurrences.queued().collect(),
        })
    }

    /// Read urgent evidence for an event belonging to the requested role.
    pub fn urgent(&self, role: &str, event: u8) -> Option<UrgentView> {
        (role == self.role && usize::from(event) < self.event_count).then(|| UrgentView {
            stage: self.model.stage(event),
            age: self.model.age_secs(event),
            fallback_at: self.model.fallback_secs(event),
            operator_at: self.model.operator_secs(event),
            session_at: self.model.session_secs(event),
        })
    }
}
