use chrono::{DateTime, Utc};

pub(super) trait Clock {
    fn now(&self) -> i64;
}

pub(super) fn timestamp(seconds: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(seconds, 0).unwrap_or(DateTime::UNIX_EPOCH)
}

pub(super) struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> i64 {
        Utc::now().timestamp()
    }
}

#[cfg(test)]
pub(super) struct FakeClock(pub i64);

#[cfg(test)]
impl Clock for FakeClock {
    fn now(&self) -> i64 {
        self.0
    }
}
