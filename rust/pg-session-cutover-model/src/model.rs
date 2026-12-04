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

    /// Maximum time between supervisor passes used by the timing model.
    pub fn supervisor_secs(&self) -> u16 {
        self.p.supervisor_secs
    }
}
