//! Exact-head landing diagnostics shared by the CLI and the oversight inbox.
use serde::Serialize;

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Status {
    InTrain(u64),
    Draft(u64),
    Red(u64, String),
    Conflict(u64, Vec<String>),
    NoPullRequest,
    ReviewUncounted,
    Pending(u64),
    Ready(u64),
}

#[derive(Debug, Serialize)]
pub(crate) struct Waiting {
    pub head: String,
    pub accepted_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub green_at: Option<i64>,
    pub age_seconds: i64,
    pub status: Status,
    #[serde(skip)]
    pub recheck: Option<super::reseat::Owner>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recheck_state: Option<String>,
}

impl Waiting {
    /// Compute age from the acceptance timestamp and the observer's clock.
    pub(crate) fn new(head: String, accepted_at: i64, now: i64, status: Status) -> Self {
        Self {
            head,
            accepted_at,
            green_at: None,
            age_seconds: now.saturating_sub(accepted_at).max(0),
            status,
            recheck: None,
            recheck_state: None,
        }
    }

    /// Flag invalidated reviews immediately and overdue heads outside another train.
    pub(crate) fn alarm(&self) -> bool {
        match self.status {
            Status::ReviewUncounted => true,
            Status::InTrain(_) => false,
            Status::Ready(_) => self.overdue_ready_since().is_some(),
            _ => self.age_seconds > 3600,
        }
    }

    /// Return when both readiness conditions first held, if their overlap exceeds an hour.
    fn overdue_ready_since(&self) -> Option<chrono::DateTime<chrono::Utc>> {
        let since = self.accepted_at.max(self.green_at?);
        let ready_age = self
            .age_seconds
            .saturating_sub(since.saturating_sub(self.accepted_at));
        (ready_age > 3600)
            .then(|| chrono::DateTime::from_timestamp(since, 0))
            .flatten()
    }

    /// Render the reason and elapsed acceptance time for the landing owner.
    pub(crate) fn line(&self) -> String {
        if let Status::Ready(pr) = self.status {
            if let Some(since) = self.overdue_ready_since() {
                let at = since.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
                return format!("READY {pr} {} since {at}: merge?", self.head);
            }
        }
        let mut reason = match &self.status {
            Status::InTrain(pr) => format!("in train #{pr}"),
            Status::Draft(pr) => format!("draft #{pr}"),
            Status::Red(pr, check) => format!("gate red #{pr} {check:?}"),
            Status::Conflict(pr, files) if files.is_empty() => {
                format!("conflict #{pr}, paths unavailable")
            }
            Status::Conflict(pr, files) => format!("conflict #{pr} {files:?}"),
            Status::NoPullRequest => "no pull request".into(),
            Status::ReviewUncounted => {
                "acceptance no longer counted by the current seat policy".into()
            }
            Status::Pending(pr) => format!("gate or mergeability pending #{pr}"),
            Status::Ready(pr) => format!("ready #{pr}"),
        };
        if let Some(recheck) = &self.recheck_state {
            reason.push_str(", ");
            reason.push_str(recheck);
        }
        let level = if self.alarm() { "ALARM" } else { "ACCEPTED" };
        format!(
            "{level} {} {} min {reason}",
            self.head,
            self.age_seconds / 60
        )
    }
}

#[cfg(test)]
#[path = "waiting_tests.rs"]
mod tests;
