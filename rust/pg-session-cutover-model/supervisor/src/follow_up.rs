use std::collections::BTreeMap;

use pg_session_cutover_model::{Event, Life};
use serde::Deserialize;

use crate::supervisor::{check, Denial, Supervisor};

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd)]
#[serde(rename_all = "snake_case")]
pub enum Beat {
    RouterHeartbeat,
    BuildL1,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FollowUp {
    pub at: u64,
    pub state: FollowUpState,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FollowUpState {
    Scheduled,
    Queued,
    Received,
    Canceled,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
/// Stable identity and payload of scheduled work within one role.
pub enum Occurrence {
    FollowUp(String, u64),
    Beat(Beat, u64),
}

impl Occurrence {
    fn at(&self) -> u64 {
        match self {
            Self::FollowUp(_, at) | Self::Beat(_, at) => *at,
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Occurrences(BTreeMap<Occurrence, FollowUpState>);

impl Occurrences {
    pub(crate) fn schedule(&mut self, occurrence: Occurrence, now: u64) -> Result<(), Denial> {
        use std::collections::btree_map::Entry;

        if let Entry::Vacant(entry) = self.0.entry(occurrence) {
            check(entry.key().at() >= now, Denial::Time)?;
            entry.insert(FollowUpState::Scheduled);
        }
        Ok(())
    }

    pub(crate) fn cancel(&mut self, occurrence: Occurrence) -> Result<(), Denial> {
        let state = self
            .0
            .get_mut(&occurrence)
            .filter(|state| matches!(state, FollowUpState::Scheduled | FollowUpState::Canceled))
            .ok_or(Denial::Occurrence)?;
        // Keep the occurrence so a duplicate scheduling input cannot resurrect it.
        *state = FollowUpState::Canceled;
        Ok(())
    }

    fn queue_due(&mut self, now: u64) -> bool {
        let mut queued = false;
        for (occurrence, state) in &mut self.0 {
            if *state == FollowUpState::Scheduled && occurrence.at() <= now {
                *state = FollowUpState::Queued;
                queued = true;
            }
        }
        queued
    }

    pub(crate) fn change_queued(&mut self, next: FollowUpState) {
        for state in self
            .0
            .values_mut()
            .filter(|state| **state == FollowUpState::Queued)
        {
            *state = next;
        }
    }

    pub(crate) fn queued(&self) -> impl Iterator<Item = &Occurrence> {
        self.0.iter().filter_map(|(occurrence, &state)| {
            (state == FollowUpState::Queued).then_some(occurrence)
        })
    }

    pub(crate) fn follow_ups(&self) -> BTreeMap<String, FollowUp> {
        // BTreeMap visits each job's times in ascending order. Keep its latest record.
        let mut jobs = BTreeMap::new();
        for (occurrence, &state) in &self.0 {
            if let Occurrence::FollowUp(job, at) = occurrence {
                jobs.insert(job.clone(), FollowUp { at: *at, state });
            }
        }
        jobs
    }
}

impl Supervisor {
    pub(crate) fn window_end(&mut self) -> Result<(), Denial> {
        self.observes_wait()?;
        check(self.model.life() != Life::Stopped, Denial::Quiescence)?;
        if self.occurrences.queue_due(self.now) {
            self.model.apply(Event::Signal)?;
        }
        Ok(())
    }
}
