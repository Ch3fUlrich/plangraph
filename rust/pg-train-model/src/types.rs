/// A part identity and its exact head at registration.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct PartHead {
    pub id: u64,
    pub head: u64,
}

/// The latest full main run observed for its exact tip.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MainRun {
    pub order: u64,
    pub tip: u64,
    pub green: bool,
}

/// Opaque identities for one pushed train and its immutable replay inputs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Binding {
    pub train: u64,
    pub base: u64,
    pub head: u64,
    pub tree: u64,
    pub manifest: u64,
}

/// The ordered forge identity of a workflow run and its retry.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Attempt {
    pub run: u64,
    pub number: u32,
}

/// The full-host producer's verdict, abstracted for the model.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SuiteVerdict {
    FullGreen,
    MissingWindows,
    IncompleteShards,
    Red,
}

/// The model's projection of one verified full-host suite receipt.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SuiteReceipt {
    pub binding: Binding,
    pub attempt: Attempt,
    pub verdict: SuiteVerdict,
}

/// Protected inputs supplied by the replay, suite and review actors.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Evidence {
    pub replay: Binding,
    pub suite: SuiteReceipt,
    pub delta_seat: u64,
}

/// In-memory authorization for one model train.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GoRow {
    pub(crate) binding: Binding,
    pub(crate) main: MainRun,
    pub(crate) attempt: Attempt,
    pub(crate) delta_seat: u64,
}

impl GoRow {
    /// The train this row authorizes.
    pub fn binding(&self) -> Binding {
        self.binding
    }
}

/// Which guard prevented an actor from advancing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Refusal {
    SeatOwned,
    PartMoved,
    NoEligibleParts,
    TrainActive,
    TrainMissing,
    TrainMismatch,
    TrainIdUsed,
    MainNotGreen,
    StaleBase,
    AlreadyPushed,
    NotPushed,
    HeadMoved,
    AttemptStale,
    ReplayUnbound,
    SuiteUnbound,
    Suite(SuiteVerdict),
    DeltaMissing,
    GoMissing,
    GoStale,
}
