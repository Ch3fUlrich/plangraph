use super::*;

impl Model {
    /// Record the forge's current train PR head. A head movement invalidates a published row.
    pub fn observe_train_head(&mut self, train: u64, head: u64) -> Result<(), Refusal> {
        let pushed = self.pushed_mut(train)?;
        if pushed.observed_head != head {
            pushed.observed_head = head;
            pushed.go = None;
        }
        Ok(())
    }

    /// Record the newest workflow attempt known for this pushed train.
    pub fn observe_attempt(&mut self, binding: Binding, attempt: Attempt) -> Result<(), Refusal> {
        self.require_pushed_binding(binding)?;
        let pushed = self.pushed_mut(binding.train)?;
        if pushed
            .latest_attempt
            .map_or(true, |latest| latest < attempt)
        {
            pushed.latest_attempt = Some(attempt);
        }
        Ok(())
    }

    /// Record a witnessed ACCEPT on this exact train delta.
    pub fn accept_delta(&mut self, binding: Binding, seat: u64) -> Result<(), Refusal> {
        self.require_pushed_binding(binding)?;
        self.claim_seat(seat, Subject::Delta(binding))
    }

    /// Publish a model row using replay, latest full-host suite evidence and the exact delta seat.
    pub fn publish_go(&mut self, evidence: Evidence) -> Result<GoRow, Refusal> {
        let binding = evidence.replay;
        let pushed = self.require_landable(binding)?;
        if evidence.suite.binding != binding {
            return Err(Refusal::SuiteUnbound);
        }
        if pushed.latest_attempt != Some(evidence.suite.attempt) {
            return Err(Refusal::AttemptStale);
        }
        if evidence.suite.verdict != SuiteVerdict::FullGreen {
            return Err(Refusal::Suite(evidence.suite.verdict));
        }
        if self.seats.get(&evidence.delta_seat) != Some(&Subject::Delta(binding)) {
            return Err(Refusal::DeltaMissing);
        }

        let row = GoRow {
            binding,
            main: self.main,
            attempt: evidence.suite.attempt,
            delta_seat: evidence.delta_seat,
        };
        self.pushed_mut(binding.train)?.go = Some(row);
        Ok(row)
    }

    /// Recheck and consume the stored row in the same model transition as landing the train.
    pub fn land(&mut self, binding: Binding) -> Result<Vec<PartHead>, Refusal> {
        let pushed = self.require_landable(binding)?;
        let row = pushed.go.ok_or(Refusal::GoMissing)?;
        if row.main != self.main || Some(row.attempt) != pushed.latest_attempt {
            return Err(Refusal::GoStale);
        }

        let selected: Vec<_> = self
            .frozen(binding.train)?
            .parts
            .iter()
            .map(|part| part.head)
            .collect();
        self.advance_main(binding.base, binding.head)?;
        self.landed.extend(selected.iter().copied());
        self.queue.retain(|part| !self.landed.contains(&part.head));
        self.active = None;
        Ok(selected)
    }

    fn require_pushed_binding(&self, binding: Binding) -> Result<&Pushed, Refusal> {
        let pushed = self
            .frozen(binding.train)?
            .pushed
            .as_ref()
            .ok_or(Refusal::NotPushed)?;
        if pushed.binding != binding {
            return Err(Refusal::ReplayUnbound);
        }
        Ok(pushed)
    }

    fn require_landable(&self, binding: Binding) -> Result<&Pushed, Refusal> {
        let pushed = self.require_pushed_binding(binding)?;
        if pushed.observed_head != binding.head {
            return Err(Refusal::HeadMoved);
        }
        self.require_main(binding.base)?;
        self.require_current_parts(self.frozen(binding.train)?)?;
        Ok(pushed)
    }

    fn pushed_mut(&mut self, train: u64) -> Result<&mut Pushed, Refusal> {
        self.frozen_mut(train)?
            .pushed
            .as_mut()
            .ok_or(Refusal::NotPushed)
    }
}
