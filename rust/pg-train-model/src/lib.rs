//! Executable specification of train selection, evidence publication and consumption.
//! Each call represents one atomic actor step. All identities are local to one model repository.
mod go;
mod selection;
mod types;

use std::collections::{BTreeMap, BTreeSet};

pub use types::*;

/// State of one repository's abstract train actors.
#[derive(Clone, Debug)]
pub struct Model {
    tip: u64,
    main: MainRun,
    queue: Vec<Part>,
    landed: BTreeSet<PartHead>,
    seats: BTreeMap<u64, Subject>,
    reviewed_parts: BTreeSet<PartHead>,
    active: Option<Frozen>,
    last_train: Option<u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Part {
    head: PartHead,
    parent: Option<PartHead>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Subject {
    Part(PartHead),
    Delta(Binding),
}

#[derive(Clone, Debug)]
struct Frozen {
    id: u64,
    base: u64,
    parts: Vec<Part>,
    pushed: Option<Pushed>,
}

#[derive(Clone, Debug)]
struct Pushed {
    binding: Binding,
    observed_head: u64,
    latest_attempt: Option<Attempt>,
    go: Option<GoRow>,
}

impl Model {
    /// Start with one observation of main and an empty train queue.
    pub fn new(main: MainRun) -> Self {
        Self {
            tip: main.tip,
            main,
            queue: Vec::new(),
            landed: BTreeSet::new(),
            seats: BTreeMap::new(),
            reviewed_parts: BTreeSet::new(),
            active: None,
            last_train: None,
        }
    }

    /// Record an authoritative movement of main, separate from its full-run verdict.
    pub fn advance_main(&mut self, expected: u64, tip: u64) -> Result<(), Refusal> {
        if self.tip != expected {
            return Err(Refusal::StaleBase);
        }
        if self.tip != tip {
            self.tip = tip;
            // Returning to the same tip later must still require a new observation.
            self.main.green = false;
        }
        Ok(())
    }

    /// Accept a newer full-run observation only for the current main tip.
    pub fn observe_main(&mut self, run: MainRun) {
        if run.tip == self.tip && run.order > self.main.order {
            self.main = run;
        }
    }

    fn require_main(&self, base: u64) -> Result<(), Refusal> {
        if self.tip != base {
            return Err(Refusal::StaleBase);
        }
        if self.main.tip != base || !self.main.green {
            return Err(Refusal::MainNotGreen);
        }
        Ok(())
    }

    fn claim_seat(&mut self, seat: u64, subject: Subject) -> Result<(), Refusal> {
        if self.seats.get(&seat).is_some_and(|owner| *owner != subject) {
            return Err(Refusal::SeatOwned);
        }
        self.seats.insert(seat, subject);
        Ok(())
    }

    fn frozen(&self, train: u64) -> Result<&Frozen, Refusal> {
        let frozen = self.active.as_ref().ok_or(Refusal::TrainMissing)?;
        if frozen.id != train {
            return Err(Refusal::TrainMismatch);
        }
        Ok(frozen)
    }

    fn frozen_mut(&mut self, train: u64) -> Result<&mut Frozen, Refusal> {
        self.active
            .as_mut()
            .ok_or(Refusal::TrainMissing)
            .and_then(|frozen| {
                if frozen.id == train {
                    Ok(frozen)
                } else {
                    Err(Refusal::TrainMismatch)
                }
            })
    }
}
