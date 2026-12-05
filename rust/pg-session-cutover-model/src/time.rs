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
        let observing = self.mode.observes_wait();
        let e = self.events.get_mut(usize::from(id)).ok_or(Denied::Guard)?;
        Self::guard(e.stage == Stage::Future)?;
        // A role that is off still hands events over through the existing wake path.
        (e.stage, e.binding, e.fallback_at) =
            (Stage::Occurred, observing, (!observing).then_some(0));
        if !observing {
            self.wake();
        }
        Ok(())
    }

    pub(crate) fn wake(&mut self) {
        self.session.notify |= self.session.life != Life::Stopped;
    }

    pub(crate) fn receive(&mut self) {
        for e in &mut self.events {
            if e.open() && (e.fallback_at.is_some() || e.stage == Stage::Fired) {
                e.stage = Stage::Received;
            }
        }
    }

    pub(crate) fn escalate(&mut self, id: u8) -> Result<(), Denied> {
        let i = usize::from(id);
        let e = self.events.get(i).ok_or(Denied::Guard)?;
        Self::guard(self.takeover_due(e))?;
        self.events[i].fallback_at = Some(e.age);
        self.wake();
        Ok(())
    }

    pub(crate) fn alarm(&mut self, id: u8) -> Result<(), Denied> {
        let i = usize::from(id);
        let e = self.events.get(i).ok_or(Denied::Guard)?;
        Self::guard(self.alarm_due(e))?;
        self.events[i].operator_at = Some(e.age);
        Ok(())
    }

    fn takeover_due(&self, e: &Evt) -> bool {
        e.binding && e.open() && e.fallback_at.is_none() && e.age >= self.at(e, |b| b.takeover_secs)
    }

    fn alarm_due(&self, e: &Evt) -> bool {
        e.binding && e.open() && e.operator_at.is_none() && e.age >= self.alarm_at(e)
    }

    pub(crate) fn alarm_at(&self, e: &Evt) -> u8 {
        if self.supervised {
            self.at(e, |b| b.bound_secs)
        } else {
            self.at(e, |b| b.alarm_secs)
        }
    }

    pub(crate) fn supervise(&mut self) -> Result<(), Denied> {
        for id in 0..self.events.len() as u8 {
            if self.takeover_due(&self.events[usize::from(id)]) {
                self.escalate(id)?;
            }
            if self.alarm_due(&self.events[usize::from(id)]) {
                self.alarm(id)?;
            }
        }
        if self.unattended() {
            self.wake();
            self.asleep_age = 0;
        }
        Ok(())
    }

    /// A queued wake can get lost. Nudge eligibility and the retry timer share this predicate.
    pub(crate) fn unattended(&self) -> bool {
        if self.supervised || self.mode == Mode::Shadow {
            return self.session.life == Life::Idle
                && !self.session.notify
                && self
                    .events
                    .iter()
                    .any(|e| e.open() && e.fallback_at.is_some());
        }
        self.session.life == Life::Idle
            && (self.mode == Mode::Active || self.pending().next().is_some())
            && (!self.session.armed
                || self
                    .pending()
                    .any(|e| e.age >= self.at(e, |b| b.takeover_secs)))
    }

    fn due(&self) -> bool {
        // A receipt and a pass can both run at the inclusive ceiling. Resolve either
        // before time advances so the alarm cannot slip by another supervisor period.
        let alarm_grace = if self.supervised { 0 } else { self.sup() };
        self.pending().any(|e| {
            (e.fallback_at.is_none() && e.age >= self.at(e, |b| b.takeover_secs) + self.sup())
                || (e.operator_at.is_none() && e.age >= self.alarm_at(e) + alarm_grace)
                // Busy sessions report a miss. An idle/dead session must act at the bound.
                || (self.session.life != Life::Active && e.age == self.at(e, |b| b.bound_secs))
        }) || (self.unattended() && self.asleep_age >= self.sup())
            || self.launch_overdue()
            || self.exhaustion_due()
    }

    /// Recovery hands the successor only fallback payloads; fired waits belong to the old session.
    pub(crate) fn recover(&mut self) -> Result<(), Denied> {
        Self::guard(
            self.session.life != Life::Active
                && self
                    .pending()
                    .any(|e| e.fallback_at.is_some() && e.age >= self.at(e, |b| b.alarm_secs)),
        )?;
        self.recover_slot()?;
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
        if self.exhausted() {
            self.exhausted_age = self.exhausted_age.saturating_add(1);
        }
        for e in self.events.iter_mut().filter(|e| e.open()) {
            e.age = (e.age + 1).min(MAX_TICKS as u8);
        }
        if let Some(r) = self.recycle.as_mut() {
            if r.phase != Phase::StopPending {
                r.age = r.age.saturating_add(1);
            }
        }
        if let Some(arm) = self.arm.as_mut() {
            arm.elapsed = arm.elapsed.saturating_add(1);
        }
        Ok(())
    }
}
