use crate::*;

impl Model {
    /// Apply one atomic transition. A refused event leaves the model exactly as it was.
    pub fn apply(&mut self, event: Event) -> Result<(), Denied> {
        let mut next = self.clone();
        next.step(event)?;
        if !next.unattended() {
            next.asleep_age = 0;
        }
        // A window lives only while its wait is armed; crash, adoption, rollback and a
        // fired waiter all cancel it with the wait.
        if !next.session.armed {
            next.arm = None;
        }
        if !next.exhausted() {
            next.exhausted_age = 0;
        }
        *self = next;
        Ok(())
    }

    fn step(&mut self, event: Event) -> Result<(), Denied> {
        let life = self.session.life;
        let observing = self.mode.observes_wait();
        match event {
            Event::Tick => self.tick()?,
            Event::Occur(id) => self.occur(id)?,
            Event::Detect(id) => {
                let e = self.events.get_mut(usize::from(id)).ok_or(Denied::Guard)?;
                Self::guard(observing && e.stage == Stage::Occurred)?;
                e.stage = Stage::Detected;
            }
            Event::Arm => {
                Self::guard(observing && life == Life::Active && !self.session.armed)?;
                self.session.armed = true;
                self.start_window();
            }
            Event::WaiterFire => {
                Self::guard(
                    observing
                        && life == Life::Idle
                        && self.session.armed
                        && self.events.iter().any(|e| e.stage == Stage::Detected),
                )?;
                self.queue_detected();
            }
            Event::WakeLost => {
                Self::guard(self.session.notify)?;
                self.session.notify = false;
                // Addressed receipts can retry the original queued payload.
                if !self.supervised && self.mode != Mode::Shadow {
                    self.move_payload(Stage::Queued, Stage::Detected);
                }
            }
            Event::BeginTurn => {
                Self::guard(life == Life::Idle && self.session.notify)?;
                (self.session.life, self.session.notify) = (Life::Active, false);
                self.session.ready = false;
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
                self.slots[usize::from(self.current)] = false;
            }
            Event::Escalate(id) => self.escalate(id)?,
            Event::Alarm(id) => self.alarm(id)?,
            Event::Nudge => {
                Self::guard(self.unattended())?;
                (self.session.notify, self.asleep_age) = (true, 0);
            }
            Event::Recover => self.recover()?,
            Event::Supervise => self.supervise()?,
            Event::AdoptStopped => {
                Self::guard(life == Life::Stopped)?;
                self.session = Session::new(Life::Idle);
                self.slots[usize::from(self.current)] = true;
                if self
                    .events
                    .iter()
                    .any(|e| e.open() && e.fallback_at.is_some())
                {
                    self.wake();
                }
            }
            Event::Signal => {
                Self::guard(life != Life::Stopped)?;
                self.wake();
            }
            Event::AcceptWaitReceipt => {
                Self::guard(observing && life == Life::Idle)?;
                self.queue_detected();
            }
            Event::GrantGo => self.go = true,
            Event::Shadow => self.enter_wait(Mode::Shadow)?,
            Event::Activate => {
                Self::guard(self.go)?;
                self.enter_wait(Mode::Active)?;
            }
            Event::Rollback => {
                Self::guard(observing)?;
                self.force_off();
                self.abort_unadopted();
            }
            Event::RevokeGo => {
                self.go = false;
                if self.mode == Mode::Active {
                    self.force_off();
                }
                self.abort_unadopted();
            }
            Event::CardReady => {
                Self::guard(life == Life::Idle)?;
                self.session.ready = true;
            }
            Event::BeginRecycle => self.begin_recycle()?,
            Event::ConfirmRecycle => self.confirm_recycle()?,
            Event::AdoptRecycle => self.adopt_recycle()?,
            Event::AbortRecycle => self.abort_recycle()?,
            Event::CrashSlot(slot) => self.crash_slot(slot)?,
            Event::StopOk => self.stop(true)?,
            Event::StopFail => self.stop(false)?,
            Event::SlotExhaustedAlarm => self.raise_slot_alarm()?,
            Event::SendMsg => self.add_message()?,
            Event::ReadMsg { msg, session } => self.read_message(msg, session)?,
            Event::HandleMsg { msg, session } => self.handle_message(msg, session)?,
            Event::WindowEnd { slot, arm } => self.window_end(slot, arm)?,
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

    fn queue_detected(&mut self) {
        self.move_payload(Stage::Detected, Stage::Queued);
        (self.session.armed, self.session.notify) = (false, true);
    }

    pub(crate) fn clear_wait(&mut self) {
        self.session.armed = false;
        self.move_payload(Stage::Queued, Stage::Detected);
        self.move_payload(Stage::Fired, Stage::Detected);
    }

    /// Bind pending work only if the role can still meet its timing obligations.
    fn enter_wait(&mut self, mode: Mode) -> Result<(), Denied> {
        Self::guard(self.mode == Mode::Off || (self.mode == Mode::Shadow && mode == Mode::Active))?;
        if self.events.iter().any(|e| {
            e.open()
                && (e.age >= self.at(e, |b| b.bound_secs)
                    || (e.operator_at.is_none() && e.age >= self.alarm_at(e)))
        }) {
            return Err(Denied::Overdue);
        }
        for e in self.events.iter_mut().filter(|e| e.open()) {
            e.binding = true;
        }
        self.mode = mode;
        Ok(())
    }

    fn force_off(&mut self) {
        if self.supervised || self.mode == Mode::Shadow {
            self.session.notify = false;
        }
        self.mode = Mode::Off;
        self.clear_wait();
        for e in self.events.iter_mut().filter(|e| e.open()) {
            e.fallback_at.get_or_insert(e.age);
        }
        if self.events.iter().any(Evt::open) {
            self.wake();
        }
    }
}
