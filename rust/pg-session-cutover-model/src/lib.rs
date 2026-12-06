//! Pure model of the urgent-event timing of one orchestrator role: an event is one atomic
//! transition. Refusals are atomic, and a missed session deadline remains visible after receipt.
mod invariants;
mod model;
mod params;
mod recycle;
mod time;
mod transition;
mod types;

pub use model::Model;
pub use params::*;
pub use types::*;
