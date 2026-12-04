use crate::UrgentClass;

/// Shadow models the digest wait against synthetic inputs.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Mode {
    Off,
    Shadow,
    Active,
}

impl Mode {
    pub(crate) fn observes_wait(self) -> bool {
        self != Self::Off
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Life {
    Idle,
    Active,
    Stopped,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct Session {
    pub life: Life,
    pub notify: bool,
    pub armed: bool,
}

impl Session {
    pub fn new(life: Life) -> Self {
        Self {
            life,
            notify: false,
            armed: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Stage {
    Future,
    Occurred,
    Detected,
    /// Included in a wake queued for the current session.
    Queued,
    /// In the current session's turn payload, pending receipt.
    Fired,
    Received,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct Evt {
    pub class: UrgentClass,
    pub stage: Stage,
    pub age: u8,
    /// Age in ticks when today's wake path took over.
    pub fallback_at: Option<u8>,
    /// Held to its deadline in every mode: it occurred while active or was pending at `Activate`.
    pub binding: bool,
    /// Age in ticks when the operator was informed.
    pub operator_at: Option<u8>,
}

impl Evt {
    pub fn open(&self) -> bool {
        !matches!(self.stage, Stage::Future | Stage::Received)
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Event {
    Tick,
    Occur(u8),
    /// A successful source read makes this event eligible for the armed wait.
    Detect(u8),
    Arm,
    WaiterFire,
    WakeLost,
    BeginTurn,
    EndTurn,
    Receive,
    Crash,
    Escalate(u8),
    Alarm(u8),
    Nudge,
    /// The authorized recovery of an idle or dead session; its successor reads what it receives.
    Recover,
    /// Run the urgent takeover, alarm and wake retry for one pass.
    Supervise,
    /// Install an idle successor after the caller has fenced the stopped owner.
    AdoptStopped,
    /// Queue a wake for the current live owner.
    Signal,
    /// Queue detected events after an addressed waiter receipt was validated.
    AcceptWaitReceipt,
    GrantGo,
    Shadow,
    Activate,
    Rollback,
    RevokeGo,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Denied {
    Guard,
    Deadline,
    Overdue,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Invariant {
    UrgentBound,
    /// A session has read every binding event by its bound, whatever it is doing; the alarm
    /// does not stand in for it.
    SessionBound,
    /// An owed supervisor retry is never idle for more than one pass.
    Unattended,
}
