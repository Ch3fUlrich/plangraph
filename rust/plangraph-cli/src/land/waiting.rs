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
            age_seconds: now.saturating_sub(accepted_at).max(0),
            status,
            recheck: None,
            recheck_state: None,
        }
    }

    /// Flag invalidated reviews immediately and still-counted heads after an hour outside a train.
    pub(crate) fn alarm(&self) -> bool {
        match self.status {
            Status::ReviewUncounted => true,
            Status::InTrain(_) => false,
            _ => self.age_seconds > 3600,
        }
    }

    /// Render the reason and elapsed acceptance time for the landing owner.
    pub(crate) fn line(&self) -> String {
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
