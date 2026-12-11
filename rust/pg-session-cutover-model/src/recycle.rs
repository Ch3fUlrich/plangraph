//! Replacement of the current session, slot exhaustion, direct messages and the quiet window.
//! A replacement never writes an urgent receipt: urgent events stay pending until `Receive`
//! sees a fired payload or an authorized fallback.
use crate::*;

const MAX_MESSAGES: usize = 64;

impl Model {
    /// A stopped predecessor, or an idle one with its ready card, may be replaced.
    fn quiescent(&self) -> bool {
        match self.session.life {
            Life::Stopped => true,
            Life::Idle => self.session.ready,
            Life::Active => false,
        }
    }

    fn launch_ticks(&self) -> u8 {
        Params::ticks(self.p.launch_secs)
    }

    pub(crate) fn window_ticks(&self) -> u8 {
        Params::ticks(self.p.window_secs)
    }

    /// The unadopted replacement, if one is reserved.
    fn unadopted(&self) -> Option<Recycle> {
        self.recycle
            .filter(|r| matches!(r.phase, Phase::Launching | Phase::Confirmed))
    }

    /// An unadopted replacement has reached its launch deadline and must be aborted.
    pub(crate) fn launch_overdue(&self) -> bool {
        self.unadopted()
            .is_some_and(|r| r.age >= self.launch_ticks())
    }

    /// Reserve the lowest unused slot, live and fenced.
    fn reserve(&mut self) -> Result<u8, Denied> {
        Self::guard(self.slots.len() < usize::from(self.p.slots))?;
        self.slots.push(true);
        Ok((self.slots.len() - 1) as u8)
    }

    /// Both replacement paths require live authorization and a safe handoff point.
    fn require_replacement(&self) -> Result<(), Denied> {
        Self::guard(
            self.mode == Mode::Active && self.go && self.recycle.is_none() && self.quiescent(),
        )
    }

    /// Reserve a fenced successor while the predecessor remains current.
    pub(crate) fn begin_recycle(&mut self) -> Result<(), Denied> {
        self.require_replacement()?;
        let successor = self.reserve()?;
        self.recycle = Some(Recycle {
            predecessor: self.current,
            successor,
            phase: Phase::Launching,
            age: 0,
        });
        Ok(())
    }

    /// The live unadopted successor before its launch deadline, in `phase`.
    fn in_time(&self, phase: Phase) -> Result<Recycle, Denied> {
        let r = self
            .recycle
            .filter(|r| r.phase == phase)
            .ok_or(Denied::Guard)?;
        Self::guard(self.slot_live(r.successor) && r.age < self.launch_ticks())?;
        Ok(r)
    }

    pub(crate) fn confirm_recycle(&mut self) -> Result<(), Denied> {
        let r = self.in_time(Phase::Launching)?;
        self.recycle = Some(Recycle {
            phase: Phase::Confirmed,
            ..r
        });
        Ok(())
    }

    pub(crate) fn adopt_recycle(&mut self) -> Result<(), Denied> {
        let r = self.in_time(Phase::Confirmed)?;
        Self::guard(self.quiescent())?;
        self.install(r.successor);
        self.recycle = Some(Recycle {
            phase: Phase::StopPending,
            ..r
        });
        Ok(())
    }

    /// Make `slot` current with an idle session: the predecessor's wait is revoked, its
    /// queued and fired payloads return to detected, and every unhandled direct message of
    /// the predecessor or the inbox moves to the new session unread.
    fn install(&mut self, slot: u8) {
        let predecessor = self.current;
        self.clear_wait();
        self.session = Session::new(Life::Idle);
        self.current = slot;
        for m in self.messages.iter_mut().filter(|m| !m.handled) {
            if matches!(m.location, Location::Inbox) || m.location == Location::Slot(predecessor) {
                (m.location, m.read) = (Location::Slot(slot), false);
            }
        }
    }

    pub(crate) fn abort_recycle(&mut self) -> Result<(), Denied> {
        let r = self.unadopted().ok_or(Denied::Guard)?;
        self.slots[usize::from(r.successor)] = false;
        self.recycle = None;
        Ok(())
    }

    /// Rollback and GO revocation abort an unadopted launch and keep a pending cleanup.
    pub(crate) fn abort_unadopted(&mut self) {
        if self.unadopted().is_some() {
            let _ = self.abort_recycle();
        }
    }

    pub(crate) fn crash_slot(&mut self, slot: u8) -> Result<(), Denied> {
        let r = self.unadopted().ok_or(Denied::Guard)?;
        Self::guard(slot == r.successor && self.slot_live(slot))?;
        self.slots[usize::from(slot)] = false;
        Ok(())
    }

    /// Stop the fenced predecessor; only it stops, whatever the mode.
    pub(crate) fn stop(&mut self, ok: bool) -> Result<(), Denied> {
        let r = self
            .recycle
            .filter(|r| r.phase == Phase::StopPending)
            .ok_or(Denied::Guard)?;
        if ok {
            self.slots[usize::from(r.predecessor)] = false;
            self.recycle = None;
        }
        Ok(())
    }

    /// S1 recovery as one compound step: reserve a slot, install it as an adoption does, and
    /// stop the old session. The caller then supplies the authorized fallback receipt.
    pub(crate) fn recover_slot(&mut self) -> Result<(), Denied> {
        self.require_replacement()?;
        let old = self.current;
        let slot = self.reserve()?;
        self.install(slot);
        self.slots[usize::from(old)] = false;
        Ok(())
    }

    /// The current session is stopped, no live replacement is in flight, every slot is
    /// consumed and direct or urgent work is pending, and no alarm was raised yet.
    pub(crate) fn exhausted(&self) -> bool {
        self.session.life == Life::Stopped
            && !self
                .unadopted()
                .is_some_and(|r| self.slot_live(r.successor))
            && self.slots.len() >= usize::from(self.p.slots)
            && !self.slot_alarm
            && (self.messages.iter().any(|m| !m.handled) || self.events.iter().any(Evt::open))
    }

    /// The exhausted-slot obligation is owed for a full supervisor pass.
    pub(crate) fn exhaustion_due(&self) -> bool {
        self.exhausted() && self.exhausted_age >= Params::ticks(self.p.supervisor_secs)
    }

    pub(crate) fn raise_slot_alarm(&mut self) -> Result<(), Denied> {
        Self::guard(self.exhausted())?;
        (self.slot_alarm, self.exhausted_age) = (true, 0);
        Ok(())
    }

    pub(crate) fn add_message(&mut self) -> Result<(), Denied> {
        Self::guard(self.messages.len() < MAX_MESSAGES)?;
        self.messages.push(Message {
            location: Location::Inbox,
            read: false,
            handled: false,
        });
        Ok(())
    }

    /// The current session in its turn reads a message of the inbox or of its own slot.
    pub(crate) fn read_message(&mut self, msg: u8, session: u8) -> Result<(), Denied> {
        let (current, active) = (self.current, self.session.life == Life::Active);
        let m = self
            .messages
            .get_mut(usize::from(msg))
            .ok_or(Denied::Guard)?;
        Self::guard(
            session == current
                && active
                && !m.handled
                && (m.location == Location::Inbox || m.location == Location::Slot(current)),
        )?;
        (m.location, m.read) = (Location::Slot(current), true);
        Ok(())
    }

    /// Handling needs the current session's prior read and records the effect once.
    pub(crate) fn handle_message(&mut self, msg: u8, session: u8) -> Result<(), Denied> {
        let (current, active) = (self.current, self.session.life == Life::Active);
        let m = self
            .messages
            .get_mut(usize::from(msg))
            .ok_or(Denied::Guard)?;
        Self::guard(
            session == current
                && active
                && m.read
                && !m.handled
                && m.location == Location::Slot(current),
        )?;
        m.handled = true;
        Ok(())
    }

    /// Arming starts the current session's own window with a fresh identity.
    pub(crate) fn start_window(&mut self) {
        self.arm = Some(Arm {
            slot: self.current,
            id: self.next_arm,
            elapsed: 0,
        });
        self.next_arm = self.next_arm.wrapping_add(1);
    }

    /// A quiet window end queues an empty wake once, at or after its deadline, for the same
    /// idle current session and live arm.
    pub(crate) fn window_end(&mut self, slot: u8, arm: u16) -> Result<(), Denied> {
        let live = self.arm.ok_or(Denied::Guard)?;
        Self::guard(
            live.slot == slot
                && live.id == arm
                && slot == self.current
                && self.session.life == Life::Idle
                && self.session.armed
                && live.elapsed >= self.window_ticks(),
        )?;
        (self.session.armed, self.session.notify) = (false, true);
        self.arm = None;
        Ok(())
    }
}
