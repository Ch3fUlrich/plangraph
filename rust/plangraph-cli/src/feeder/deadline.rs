use std::cell::Cell;
use std::time::{Duration, Instant};

pub(super) const DEADLINE: &str = "tick_deadline";
#[derive(Clone, Copy)]
pub(super) struct Deadlines {
    pub work: Instant,
    pub launch: Instant,
    pub hard: Instant,
}
thread_local! { static DEADLINES: Cell<Option<Deadlines>> = const { Cell::new(None) }; }
pub(super) struct DeadlineGuard(Option<Deadlines>);
impl Drop for DeadlineGuard {
    fn drop(&mut self) {
        DEADLINES.set(self.0);
    }
}
impl Deadlines {
    pub fn install(self) -> DeadlineGuard {
        DeadlineGuard(DEADLINES.replace(Some(self)))
    }
}
pub(super) fn deadlines() -> Option<Deadlines> {
    DEADLINES.get()
}
pub(super) fn work_deadline() -> Option<Instant> {
    deadlines().map(|d| d.work)
}
#[derive(Debug)]
pub(super) struct WorkExpired;
impl From<WorkExpired> for String {
    fn from(_: WorkExpired) -> Self {
        DEADLINE.into()
    }
}
pub(super) fn check_work() -> Result<(), WorkExpired> {
    if work_deadline().is_some_and(|end| Instant::now() >= end) {
        Err(WorkExpired)
    } else {
        Ok(())
    }
}
pub(super) fn release_until(hard: Instant, now: Instant, pending: u32) -> Instant {
    now + (hard.saturating_duration_since(now) / pending.max(1)).min(Duration::from_secs(20))
}
pub(crate) fn request_limit(deadline: Instant, now: Instant, cap_secs: u32) -> Option<u32> {
    let remaining = deadline.saturating_duration_since(now);
    let seconds = remaining
        .as_secs()
        .saturating_add(u64::from(remaining.subsec_nanos() > 0));
    (seconds > 0).then(|| seconds.min(u64::from(cap_secs)) as u32)
}
