pub const TICK_SECS: u16 = 10;
/// "At once" (rule 3.48, D-6578): no class may have a bound above it.
pub const URGENT_BOUND_SECS: u16 = 90;
/// Latest supervisor takeover through the existing wake path under the 0810 ruling.
pub const SUPERVISOR_TAKEOVER_BOUND_SECS: u16 = 70;
pub const SUPERVISOR_SECS: u16 = 20;
pub const MAX_TICKS: u16 = 200;
/// Production session slots of one role (the historical recovery limit).
pub const SESSION_SLOTS: u8 = 2;
/// A launched successor must be confirmed and adopted within this time.
pub const LAUNCH_SECS: u16 = 30;
/// The ordinary quiet window: the ten-minute digest cadence (rule 3.48).
pub const WINDOW_SECS: u16 = 600;

/// The urgent classes of A3 requirement 1, each with its own time budget.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum UrgentClass {
    GoRow,
    GrantAnswer,
    MainRed,
    RunFailed,
    LeaseMargin,
    RoleBlocked,
}

/// Ages in seconds from occurrence. The supervisor uses the receipt bound as its alarm age.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Budget {
    pub takeover_secs: u16,
    /// Alarm and recovery threshold for the original unsupervised S1 model.
    pub alarm_secs: u16,
    /// Inclusive receipt ceiling and the supervised operator alarm threshold.
    pub bound_secs: u16,
}

impl Budget {
    pub const DEFAULT: Budget = Budget {
        takeover_secs: 40,
        alarm_secs: 60,
        bound_secs: 90,
    };
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct Params {
    pub budgets: [Budget; 6],
    pub supervisor_secs: u16,
    pub events: Vec<UrgentClass>,
    /// Session slots one model execution may allocate, one through three.
    pub slots: u8,
    pub launch_secs: u16,
    pub window_secs: u16,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ParamError {
    Tick,
    Range,
    EventCount,
    OverRuling,
    /// A step leaves the supervisor less than one pass before the next.
    SupervisorTooSlow,
    /// An urgent class cannot reach today's wake path within 70 seconds.
    TakeoverTooLate,
}

impl Params {
    pub fn production(events: Vec<UrgentClass>) -> Self {
        Self {
            budgets: [Budget::DEFAULT; 6],
            supervisor_secs: SUPERVISOR_SECS,
            events,
            slots: SESSION_SLOTS,
            launch_secs: LAUNCH_SECS,
            window_secs: WINDOW_SECS,
        }
    }

    pub fn budget(&self, class: UrgentClass) -> Budget {
        self.budgets[class as usize]
    }

    pub fn check(&self) -> Result<(), ParamError> {
        if self.events.len() > 64 {
            return Err(ParamError::EventCount);
        }
        let (b, sup) = (&self.budgets, self.supervisor_secs);
        let mut secs = [sup, self.launch_secs, self.window_secs].into_iter().chain(
            b.iter()
                .flat_map(|b| [b.takeover_secs, b.alarm_secs, b.bound_secs]),
        );
        if secs.clone().any(|s| s == 0 || s % TICK_SECS != 0) {
            return Err(ParamError::Tick);
        }
        if secs.any(|s| s / TICK_SECS > MAX_TICKS) || !(1..=3).contains(&self.slots) {
            return Err(ParamError::Range);
        }
        if b.iter().any(|b| b.bound_secs > URGENT_BOUND_SECS) {
            return Err(ParamError::OverRuling);
        }
        let paced = |b: &Budget| {
            b.takeover_secs + sup <= b.alarm_secs
                && (b.alarm_secs == b.bound_secs || b.alarm_secs + sup <= b.bound_secs)
        };
        if b.iter().all(paced) {
            Ok(())
        } else {
            Err(ParamError::SupervisorTooSlow)
        }
    }

    /// Validate both the urgent bound and the supervisor's earlier wake-path bound.
    pub fn check_supervised(&self) -> Result<(), ParamError> {
        self.check()?;
        if self.budgets.iter().any(|budget| {
            budget.takeover_secs + self.supervisor_secs > SUPERVISOR_TAKEOVER_BOUND_SECS
        }) {
            return Err(ParamError::TakeoverTooLate);
        }
        Ok(())
    }

    pub(crate) fn ticks(secs: u16) -> u8 {
        u8::try_from(secs / TICK_SECS).unwrap_or(u8::MAX)
    }
}
