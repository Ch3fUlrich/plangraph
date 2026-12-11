use super::clock::timestamp;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub(super) enum Severity {
    Info,
    Warn,
    Urgent,
}

impl Severity {
    pub(super) fn raise(self) -> Self {
        match self {
            Self::Info => Self::Warn,
            Self::Warn | Self::Urgent => Self::Urgent,
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Urgent => "URGENT",
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Signal {
    pub subject: String,
    pub window_count: Option<u64>,
    pub severity: Severity,
    pub summary: String,
    pub evidence: serde_json::Value,
}

impl Signal {
    pub(super) fn new(subject: &str, severity: Severity, summary: &str) -> Self {
        Self {
            subject: subject.into(),
            window_count: None,
            severity,
            summary: one_line(summary, 200),
            evidence: serde_json::json!({}),
        }
    }
}

pub(super) fn one_line(text: &str, max_chars: usize) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(max_chars)
        .collect()
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Ack {
    pub by: String,
    pub at: DateTime<Utc>,
    pub item: String,
    pub lesson: Option<String>,
    pub fix_commit: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum State {
    Open,
    Cleared,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub(super) struct Finding {
    pub schema: u32,
    pub id: String,
    pub check: String,
    pub key: String,
    pub host: String,
    pub to: Vec<String>,
    pub severity: Severity,
    pub state: State,
    pub first_seen: DateTime<Utc>,
    pub last_seen: DateTime<Utc>,
    pub count: u64,
    pub reopened: u64,
    pub summary: String,
    pub evidence: serde_json::Value,
    pub suggest: String,
    pub cleared_at: Option<DateTime<Utc>>,
    pub ack: Option<Ack>,
    #[serde(default)]
    pub(super) passes: u32,
    #[serde(default)]
    pub(super) opened_at: i64,
    #[serde(default)]
    pub(super) age_escalated: bool,
    #[serde(default)]
    pub(super) revision: u64,
    #[serde(default)]
    pub(super) probe: Option<String>,
}

impl Finding {
    pub(super) fn new(
        check: &str,
        key: String,
        host: &str,
        to: &[String],
        now: i64,
        signal: Signal,
    ) -> Self {
        let at = timestamp(now);
        let suffix = format!("{:x}", Sha256::digest(key.as_bytes()));
        let id = format!(
            "F-{}-{check}-{}",
            at.format("%Y%m%dT%H%M%SZ"),
            &suffix[..12]
        );
        Self {
            schema: 1,
            id,
            check: check.into(),
            key,
            host: host.into(),
            to: to.to_vec(),
            severity: signal.severity,
            state: State::Open,
            first_seen: at,
            last_seen: at,
            count: signal.window_count.unwrap_or(1),
            reopened: 0,
            summary: signal.summary,
            evidence: signal.evidence,
            suggest: String::new(),
            cleared_at: None,
            ack: None,
            passes: 0,
            opened_at: now,
            age_escalated: false,
            revision: 1,
            probe: None,
        }
    }

    pub(super) fn is_open(&self) -> bool {
        self.state == State::Open
    }

    pub(super) fn status(&self) -> &'static str {
        match (self.is_open(), self.ack.is_some(), self.reopened > 0) {
            (false, false, _) => "CLEARED-UNACKED",
            (false, true, _) => "CLEARED",
            (true, _, true) => "REPEAT",
            (true, _, false) => "OPEN",
        }
    }

    pub(super) fn touch(&mut self) {
        self.revision = self.revision.saturating_add(1);
    }
}
