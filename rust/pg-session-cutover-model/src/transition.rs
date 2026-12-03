use crate::*;

impl Model {
    /// Apply one atomic transition. A refused event leaves the model exactly as it was.
    pub fn apply(&mut self, event: Event) -> Result<(), Denied> {
        let mut next = self.clone();
        next.step(event)?;
        if !next.unattended() {
            next.asleep_age = 0;
        }
        *self = next;
        Ok(())
    }

    fn step(&mut self, event: Event) -> Result<(), Denied> {
        let life = self.session.life;
        let active = self.mode == Mode::Active;
        match event {
            Event::Tick => self.tick()?,
            Event::Occur(id) => self.occur(id)?,
            Event::Detect(id) => {
                let e = self.events.get_mut(usize::from(id)).ok_or(Denied::Guard)?;
                Self::guard(active && e.stage == Stage::Occurred)?;
                e.stage = Stage::Detected;
            }
            Event::Arm => {
                Self::guard(active && life == Life::Active && !self.session.armed)?;
                self.session.armed = true;
            }
            Event::WaiterFire => {
                Self::guard(
                    active
                        && life == Life::Idle
                        && self.session.armed
                        && self.events.iter().any(|e| e.stage == Stage::Detected),
                )?;
                self.move_payload(Stage::Detected, Stage::Queued);
                (self.session.armed, self.session.notify) = (false, true);
            }
            Event::WakeLost => {
                Self::guard(self.session.notify)?;
                self.session.notify = false;
                self.move_payload(Stage::Queued, Stage::Detected);
            }
            Event::BeginTurn => {
                Self::guard(life == Life::Idle && self.session.notify)?;
                (self.session.life, self.session.notify) = (Life::Active, false);
                self.move_payload(Stage::Queued, Stage::Fired);
            }
            Event::EndTurn => {
                Self::guard(life == Life::Active)?;
                self.session.life = Life::Idle;
            }
            Event::Receive => {
                Self::guard(life == Life::Active)?;
                self.receive();
            }
            Event::Crash => {
                Self::guard(life != Life::Stopped)?;
                self.clear_wait();
                self.session = Session::new(Life::Stopped);
            }
            Event::Escalate(id) => self.escalate(id)?,
            Event::Alarm(id) => self.alarm(id)?,
            Event::Nudge => {
                Self::guard(self.unattended())?;
                (self.session.notify, self.asleep_age) = (true, 0);
            }
            Event::Recover => self.recover()?,
            Event::GrantGo => self.go = true,
            Event::Activate => self.activate()?,
            Event::Rollback => {
                Self::guard(active)?;
                self.force_off();
            }
            Event::RevokeGo => {
                self.go = false;
                if active {
                    self.force_off();
                }
            }
        }
        Ok(())
    }

    pub(crate) fn guard(ok: bool) -> Result<(), Denied> {
        ok.then_some(()).ok_or(Denied::Guard)
    }

    fn move_payload(&mut self, from: Stage, to: Stage) {
        for e in self.events.iter_mut().filter(|e| e.stage == from) {
            e.stage = to;
        }
    }

    pub(crate) fn clear_wait(&mut self) {
        self.session.armed = false;
        self.move_payload(Stage::Queued, Stage::Detected);
        self.move_payload(Stage::Fired, Stage::Detected);
    }

    /// Bind pending work only if the role can still meet its timing obligations.
    fn activate(&mut self) -> Result<(), Denied> {
        Self::guard(self.mode == Mode::Off && self.go)?;
        if self.events.iter().any(|e| {
            e.open()
                && (e.age >= self.at(e, |b| b.bound_secs)
                    || (e.operator_at.is_none() && e.age >= self.at(e, |b| b.alarm_secs)))
        }) {
            return Err(Denied::Overdue);
        }
        for e in self.events.iter_mut().filter(|e| e.open()) {
            e.binding = true;
        }
        self.mode = Mode::Active;
        Ok(())
    }

    fn force_off(&mut self) {
        self.mode = Mode::Off;
        self.clear_wait();
        for e in self.events.iter_mut().filter(|e| e.open()) {
            e.fallback = true;
        }
        if self.events.iter().any(Evt::open) {
            self.wake();
        }
    }
}
