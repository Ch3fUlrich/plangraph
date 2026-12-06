use crate::*;
use std::sync::Arc;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct Model {
    pub(crate) p: Arc<Params>,
    pub(crate) supervised: bool,
    pub(crate) mode: Mode,
    /// A live GO for the role (rule 5.9). The fence and recovery of A3 requirement 7a are deployed.
    pub(crate) go: bool,
    pub(crate) session: Session,
    pub(crate) events: Vec<Evt>,
    pub(crate) asleep_age: u8,
    /// The slot of the current session; slot 0 is the first session.
    pub(crate) current: u8,
    /// Allocation history: one entry per consumed slot, `true` while its session is live.
    pub(crate) slots: Vec<bool>,
    pub(crate) recycle: Option<Recycle>,
    pub(crate) messages: Vec<Message>,
    pub(crate) arm: Option<Arm>,
    pub(crate) next_arm: u16,
    /// Ticks the exhausted-slot obligation has been owed.
    pub(crate) exhausted_age: u8,
    pub(crate) slot_alarm: bool,
}

impl Model {
    pub fn new(params: Params) -> Result<Self, ParamError> {
        params.check()?;
        Ok(Self::with_validated_params(params, false))
    }

    /// Construct the timing state for a caller that owns addressed waiter receipts.
    pub fn new_supervised(params: Params) -> Result<Self, ParamError> {
        params.check_supervised()?;
        Ok(Self::with_validated_params(params, true))
    }

    fn with_validated_params(params: Params, supervised: bool) -> Self {
        let evt = |&class| Evt {
            class,
            stage: Stage::Future,
            age: 0,
            fallback_at: None,
            binding: false,
            operator_at: None,
        };
        let events = params.events.iter().map(evt).collect();
        Self {
            p: Arc::new(params),
            supervised,
            mode: Mode::Off,
            go: false,
            session: Session::new(Life::Idle),
            events,
            asleep_age: 0,
            current: 0,
            slots: vec![true],
            recycle: None,
            messages: Vec::new(),
            arm: None,
            next_arm: 0,
            exhausted_age: 0,
            slot_alarm: false,
        }
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn life(&self) -> Life {
        self.session.life
    }

    pub fn stage(&self, event: u8) -> Stage {
        self.events[usize::from(event)].stage
    }

    pub fn age_secs(&self, event: u8) -> u16 {
        u16::from(self.events[usize::from(event)].age) * TICK_SECS
    }

    pub fn session_secs(&self, event: u8) -> Option<u16> {
        (self.stage(event) == Stage::Received).then(|| self.age_secs(event))
    }

    pub fn operator_secs(&self, event: u8) -> Option<u16> {
        self.events[usize::from(event)]
            .operator_at
            .map(|a| u16::from(a) * TICK_SECS)
    }

    /// Age at which today's wake path took over this event.
    pub fn fallback_secs(&self, event: u8) -> Option<u16> {
        self.events[usize::from(event)]
            .fallback_at
            .map(|age| u16::from(age) * TICK_SECS)
    }

    /// Whether a wake is queued for the current live session.
    pub fn wake_pending(&self) -> bool {
        self.session.notify
    }

    /// The slot of the current session.
    pub fn current_slot(&self) -> u8 {
        self.current
    }

    /// Slots consumed so far, live or stopped.
    pub fn slots_used(&self) -> usize {
        self.slots.len()
    }

    /// Whether the session in `slot` is live.
    pub fn slot_live(&self, slot: u8) -> bool {
        self.slots.get(usize::from(slot)).copied().unwrap_or(false)
    }

    /// The phase of the replacement in flight, if any.
    pub fn recycle_phase(&self) -> Option<Phase> {
        self.recycle.map(|r| r.phase)
    }

    /// The slot and identity of the live quiet-window arm.
    pub fn live_arm(&self) -> Option<(u8, u16)> {
        self.arm.map(|a| (a.slot, a.id))
    }

    pub fn message(&self, msg: u8) -> Option<Message> {
        self.messages.get(usize::from(msg)).copied()
    }

    /// Whether the exhausted-slot alarm was raised.
    pub fn slot_alarm(&self) -> bool {
        self.slot_alarm
    }

    /// Maximum time between supervisor passes used by the timing model.
    pub fn supervisor_secs(&self) -> u16 {
        self.p.supervisor_secs
    }
}
