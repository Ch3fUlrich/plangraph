use crate::*;

type Step = fn(&Budget) -> u16;

impl Model {
    pub(crate) fn at(&self, e: &Evt, step: Step) -> u8 {
        Params::ticks(step(&self.p.budget(e.class)))
    }

    fn pending(&self) -> impl Iterator<Item = &Evt> {
        self.events.iter().filter(|e| e.binding && e.open())
    }

    fn sup(&self) -> u8 {
        Params::ticks(self.p.supervisor_secs)
    }

    pub(crate) fn occur(&mut self, id: u8) -> Result<(), Denied> {
        let active = self.mode == Mode::Active;
        let e = self.events.get_mut(usize::from(id)).ok_or(Denied::Guard)?;
        Self::guard(e.stage == Stage::Future)?;
        // A role that is off still hands events over through the existing wake path.
        (e.stage, e.binding, e.fallback) = (Stage::Occurred, active, !active);
        if !active {
            self.wake();
        }
        Ok(())
    }

    pub(crate) fn wake(&mut self) {
        self.session.notify |= self.session.life != Life::Stopped;
    }

    pub(crate) fn receive(&mut self) {
        for e in &mut self.events {
            if e.open() && (e.fallback || e.stage == Stage::Fired) {
                e.stage = Stage::Received;
            }
        }
    }

    pub(crate) fn escalate(&mut self, id: u8) -> Result<(), Denied> {
        let i = usize::from(id);
        let e = self.events.get(i).ok_or(Denied::Guard)?;
        Self::guard(
            e.binding && e.open() && !e.fallback && e.age >= self.at(e, |b| b.takeover_secs),
        )?;
        self.events[i].fallback = true;
        self.wake();
        Ok(())
    }

    pub(crate) fn alarm(&mut self, id: u8) -> Result<(), Denied> {
        let i = usize::from(id);
        let e = self.events.get(i).ok_or(Denied::Guard)?;
        Self::guard(
            e.binding
                && e.open()
                && e.operator_at.is_none()
                && e.age >= self.at(e, |b| b.alarm_secs),
        )?;
        self.events[i].operator_at = Some(e.age);
        Ok(())
    }

    /// A queued wake can get lost. Nudge eligibility and the retry timer share this predicate.
    pub(crate) fn unattended(&self) -> bool {
        self.session.life == Life::Idle
            && (self.mode == Mode::Active || self.pending().next().is_some())
            && (!self.session.armed
                || self
                    .pending()
                    .any(|e| e.age >= self.at(e, |b| b.takeover_secs)))
    }

    fn due(&self) -> bool {
        let due = |e: &Evt, step| e.age >= self.at(e, step) + self.sup();
        self.pending().any(|e| {
            (!e.fallback && due(e, |b| b.takeover_secs))
                || (e.operator_at.is_none() && due(e, |b| b.alarm_secs))
                // Busy sessions report a miss. An idle/dead session must act at the bound.
                || (self.session.life != Life::Active && e.age == self.at(e, |b| b.bound_secs))
        }) || (self.unattended() && self.asleep_age >= self.sup())
    }

    /// Recovery hands the successor only fallback payloads; fired waits belong to the old session.
    pub(crate) fn recover(&mut self) -> Result<(), Denied> {
        Self::guard(
            self.session.life != Life::Active
                && self
                    .pending()
                    .any(|e| e.fallback && e.age >= self.at(e, |b| b.alarm_secs)),
        )?;
        self.clear_wait();
        self.session = Session::new(Life::Idle);
        self.asleep_age = 0;
        self.receive();
        Ok(())
    }

    pub(crate) fn tick(&mut self) -> Result<(), Denied> {
        if self.due() {
            return Err(Denied::Deadline);
        }
        if self.unattended() {
            self.asleep_age += 1;
        }
        for e in self.events.iter_mut().filter(|e| e.open()) {
            e.age = (e.age + 1).min(MAX_TICKS as u8);
        }
        Ok(())
    }
}
