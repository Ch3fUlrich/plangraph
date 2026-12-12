//! First-output deadline for a supervised review process.
use super::record::RunRecord;
use serde_json::{json, Value};
use std::time::Duration;

/// Run-record reason for a review stopped before receiving any bytes.
pub const FIRST_OUTPUT_TIMEOUT: &str = "review_first_output_timeout";

pub(super) struct ReviewInput {
    seconds: u64,
    leg: Value,
    prompt_bytes: usize,
    patch_bytes: Value,
}

impl ReviewInput {
    /// Read the admitted leg and input size without reading prompt contents.
    pub(super) fn from_record(record: &RunRecord, prompt_bytes: usize) -> Option<Self> {
        if record.get("role").and_then(Value::as_str) != Some("review") {
            return None;
        }
        let leg = record
            .get("attempts")
            .and_then(Value::as_array)
            .and_then(|attempts| attempts.last())
            .map_or(&Value::Null, |attempt| &attempt["leg"]);
        let default = crate::activity::Limits::default().first_activity_s?;
        let seconds = leg["first_output_seconds"]
            .as_u64()
            .filter(|seconds| *seconds > 0)
            .unwrap_or(default);
        Some(Self {
            seconds,
            leg: leg["id"].clone(),
            prompt_bytes,
            patch_bytes: record
                .get("review_group")
                .map_or(Value::Null, |group| group["patch_bytes"].clone()),
        })
    }

    /// Check the deadline against elapsed process time.
    pub(super) fn expired(&self, elapsed: Duration) -> bool {
        elapsed >= Duration::from_secs(self.seconds)
    }

    /// Describe the stopped attempt without storing prompt or patch contents.
    pub(super) fn event(&self) -> Value {
        json!({
            "event": FIRST_OUTPUT_TIMEOUT,
            "ts": super::finalize::now(),
            "leg": self.leg,
            "seconds": self.seconds,
            "prompt_bytes": self.prompt_bytes,
            "patch_bytes": self.patch_bytes
        })
    }
}
