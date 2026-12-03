use super::*;

impl Model {
    /// Record the part's current head and its exact dependency, preserving its queue position.
    pub fn register(&mut self, head: PartHead, parent: Option<PartHead>) {
        let part = Part { head, parent };
        if let Some(current) = self.queue.iter_mut().find(|entry| entry.head.id == head.id) {
            *current = part;
        } else {
            self.queue.push(part);
        }
    }

    /// Record a witnessed ACCEPT on the current part head and retain its run ownership.
    pub fn accept_part(&mut self, head: PartHead, seat: u64) -> Result<(), Refusal> {
        if !self.queue.iter().any(|part| part.head == head) {
            return Err(Refusal::PartMoved);
        }
        self.claim_seat(seat, Subject::Part(head))?;
        self.reviewed_parts.insert(head);
        Ok(())
    }

    /// Freeze an ordered, dependency-closed prefix of the currently reviewed queue.
    pub fn freeze(&mut self, train: u64, cap: usize) -> Result<Vec<PartHead>, Refusal> {
        if self.active.is_some() {
            return Err(Refusal::TrainActive);
        }
        if self.last_train.is_some_and(|previous| previous >= train) {
            return Err(Refusal::TrainIdUsed);
        }
        self.require_main(self.tip)?;

        let mut included = self.landed.clone();
        let mut parts = Vec::new();
        while parts.len() < cap {
            let next = self.queue.iter().find(|part| {
                self.reviewed_parts.contains(&part.head)
                    && !included.contains(&part.head)
                    && part
                        .parent
                        .map_or(true, |parent| included.contains(&parent))
            });
            let Some(part) = next else { break };
            included.insert(part.head);
            parts.push(*part);
        }
        if parts.is_empty() {
            return Err(Refusal::NoEligibleParts);
        }

        let selected = parts.iter().map(|part| part.head).collect();
        self.active = Some(Frozen {
            id: train,
            base: self.tip,
            parts,
            pushed: None,
        });
        self.last_train = Some(train);
        Ok(selected)
    }

    /// Bind the frozen selection to the result of the push actor.
    pub fn push(&mut self, binding: Binding) -> Result<(), Refusal> {
        let frozen = self.frozen(binding.train)?;
        if frozen.pushed.is_some() {
            return Err(Refusal::AlreadyPushed);
        }
        if binding.base != frozen.base {
            return Err(Refusal::StaleBase);
        }
        self.require_main(frozen.base)?;
        self.require_current_parts(frozen)?;
        self.frozen_mut(binding.train)?.pushed = Some(Pushed {
            binding,
            observed_head: binding.head,
            latest_attempt: None,
            go: None,
        });
        Ok(())
    }

    /// Apply the unpushed cutoff to the named train and leave its parts queued.
    pub fn expire_unpushed(&mut self, train: u64) -> Result<(), Refusal> {
        if self.frozen(train)?.pushed.is_some() {
            return Err(Refusal::AlreadyPushed);
        }
        self.abandon(train)
    }

    /// Close the named train without consuming its selection.
    pub fn abandon(&mut self, train: u64) -> Result<(), Refusal> {
        self.frozen(train)?;
        self.active = None;
        Ok(())
    }

    pub(super) fn require_current_parts(&self, frozen: &Frozen) -> Result<(), Refusal> {
        if frozen.parts.iter().any(|part| !self.queue.contains(part)) {
            return Err(Refusal::PartMoved);
        }
        Ok(())
    }
}
