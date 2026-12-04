use pg_session_cutover_model::Event;

use crate::supervisor::{check, Denial, Generation, Supervisor};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WaitReceipt {
    pub owner: Generation,
    pub attempt: u64,
    pub job: String,
    pub at: u64,
    pub state: ReceiptState,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Wait {
    pub attempt: u64,
    pub job: String,
    pub armed_at: u64,
    pub died_at: Option<u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReceiptState {
    Queued,
    Delivered,
    Canceled,
}

impl WaitReceipt {
    pub(crate) fn queued_for(&self, owner: Generation) -> bool {
        self.owner == owner && self.state == ReceiptState::Queued
    }
}

impl Supervisor {
    pub(crate) fn retire_wait(&mut self) {
        self.wait = None;
        if let Some(receipt) = self
            .last_receipt
            .as_mut()
            .filter(|r| r.queued_for(self.owner))
        {
            receipt.state = ReceiptState::Canceled;
        }
    }

    pub(crate) fn stop_hook(&mut self, owner: Generation, job: String) -> Result<(), Denial> {
        self.live_owner(owner)?;
        self.wait_job(&job)?;
        if let Some(wait) = &self.wait {
            return check(wait.job == job, Denial::Waiter);
        }
        if let Some(receipt) = self.last_receipt.as_ref().filter(|r| r.queued_for(owner)) {
            return check(receipt.job == job, Denial::Waiter);
        }
        self.arm(job)
    }

    pub(crate) fn arm(&mut self, job: String) -> Result<(), Denial> {
        let attempt = self.next_attempt;
        self.next_attempt = attempt.checked_add(1).ok_or(Denial::Exhausted)?;
        self.wait = Some(Wait {
            attempt,
            job,
            armed_at: self.now,
            died_at: None,
        });
        Ok(())
    }

    pub(crate) fn armed_wait(&mut self, attempt: u64) -> Result<&mut Wait, Denial> {
        self.wait
            .as_mut()
            .filter(|w| w.attempt == attempt && w.died_at.is_none())
            .ok_or(Denial::Waiter)
    }

    pub(crate) fn receive_wait(
        &mut self,
        owner: Generation,
        attempt: u64,
        job: String,
    ) -> Result<(), Denial> {
        self.live_owner(owner)?;
        check(self.armed_wait(attempt)?.job == job, Denial::Waiter)?;
        self.model.apply(Event::AcceptWaitReceipt)?;
        self.last_receipt = Some(WaitReceipt {
            owner,
            attempt,
            job,
            at: self.now,
            state: ReceiptState::Queued,
        });
        self.wait = None;
        Ok(())
    }
}
