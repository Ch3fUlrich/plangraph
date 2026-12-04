//! Resource admission shared by placement callers. Measurements and time are supplied by callers.
mod decide;
mod demand;
mod hysteresis;
pub mod learn;
pub mod ledger;
mod readiness;
mod reading;
pub mod source;

pub use decide::{decide, Choice, Policy, Refusal, Request, Reservation};
pub use demand::{Demand, RunClass};
pub use hysteresis::Watermarks;
pub use readiness::Capabilities;
pub use reading::HostReading;

#[cfg(test)]
mod tests;
