use crate::*;
use std::sync::Arc;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct Model {
    pub(crate) p: Arc<Params>,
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
        let evt = |&class| Evt {
            class,
            stage: Stage::Future,
            age: 0,
            fallback: false,
            binding: false,
            operator_at: None,
        };
        let events = params.events.iter().map(evt).collect();
        Ok(Self {
            p: Arc::new(params),
            mode: Mode::Off,
            go: false,
            session: Session::new(Life::Idle),
            events,
            asleep_age: 0,
        })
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
}
