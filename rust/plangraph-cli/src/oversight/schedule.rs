use super::{clock::Clock, config::Check};

pub(super) fn is_due(clock: &dyn Clock, check: &Check, last: Option<i64>) -> bool {
    last.is_none_or(|last| {
        let now = clock.now();
        now < last || now.saturating_sub(last) >= check.period
    })
}
