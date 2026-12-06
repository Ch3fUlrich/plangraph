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
    /// An idle session that wrote its ready card is quiescent and may be replaced.
    pub ready: bool,
}

impl Session {
    pub fn new(life: Life) -> Self {
        Self {
            life,
            notify: false,
            armed: false,
            ready: false,
        }
    }
}

/// The phase of a replacement of the current session.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Phase {
    /// The successor slot is reserved and fenced; it is not yet confirmed live.
    Launching,
    /// The same successor is confirmed live; the predecessor is still current.
    Confirmed,
    /// The successor is current; the fenced predecessor still has to stop.
    StopPending,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct Recycle {
    pub predecessor: u8,
    pub successor: u8,
    pub phase: Phase,
    /// Ticks since the launch; the launch deadline applies before adoption.
    pub age: u8,
}

/// Where a direct message is: the role inbox or a session slot.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Location {
    Inbox,
    Slot(u8),
}

/// A direct message and its handling record.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Message {
    pub location: Location,
    pub read: bool,
    /// The modeled effect and its handling record, committed once.
    pub handled: bool,
}

/// The live quiet-window countdown of one arm.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct Arm {
    pub slot: u8,
    pub id: u16,
    pub elapsed: u8,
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
    /// The idle current session wrote its ready card.
    CardReady,
    /// Reserve the lowest unused slot for a successor of the quiescent current session.
    BeginRecycle,
    /// The reserved successor is confirmed live.
    ConfirmRecycle,
    /// Make the confirmed successor current and fence the predecessor.
    AdoptRecycle,
    /// Stop the unadopted successor; its slot stays consumed.
    AbortRecycle,
    /// The reserved successor in this slot stopped before adoption.
    CrashSlot(u8),
    /// The fenced predecessor stopped.
    StopOk,
    /// Stopping the fenced predecessor failed; cleanup stays pending.
    StopFail,
    /// The supervisor raised the exhausted-slot alarm.
    SlotExhaustedAlarm,
    /// A direct message arrived in the role inbox.
    SendMsg,
    ReadMsg {
        msg: u8,
        session: u8,
    },
    HandleMsg {
        msg: u8,
        session: u8,
    },
    /// The quiet window of this slot's arm ended.
    WindowEnd {
        slot: u8,
        arm: u16,
    },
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
