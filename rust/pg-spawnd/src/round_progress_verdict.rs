//! Validate a review verdict and read bounded state snapshots.
use super::refused;
use crate::errors::ToolError;
use serde_json::{json, Value};
use std::{io::Read, path::Path};

pub(crate) fn summarize(
    value: &Value,
    run: &str,
    item: &str,
    pr: &Value,
) -> Result<Value, ToolError> {
    let invalid = || refused("round_verdict_invalid");
    if value["writer_run_id"] != run || value["item_key"] != item || &value["pr"] != pr {
        return Err(invalid());
    }
    if !matches!(
        value["verdict"].as_str(),
        Some("ACCEPT" | "REQUEST_CHANGES")
    ) {
        return Err(invalid());
    }
    let findings = value["findings"].as_array().ok_or_else(invalid)?;
    let (mut high, mut med, mut clear) = (0, 0, true);
    for finding in findings {
        let severity = finding["severity"].as_str().ok_or_else(invalid)?;
        let confirmed = finding["confirmed"].as_bool().ok_or_else(invalid)?;
        if !matches!(severity, "HIGH" | "MED" | "LOW")
            || finding["text"].as_str().is_none_or(|s| s.trim().is_empty())
            || finding.get("clear_fix").is_some_and(|v| !v.is_boolean())
        {
            return Err(invalid());
        }
        if confirmed {
            match severity {
                "HIGH" => high += 1,
                "MED" => {
                    med += 1;
                    clear &= finding["clear_fix"] == true;
                }
                _ => {}
            }
        }
    }
    if value["verdict"] == "ACCEPT" && high + med != 0 {
        return Err(invalid());
    }
    Ok(json!({"confirmed_blockers":high + med,
        "narrow_fix_eligible":high == 0 && (1..=2).contains(&med) && clear,
        "verdict":value}))
}
pub(crate) fn read_json(path: &Path) -> Result<Value, ToolError> {
    let read = || -> std::io::Result<Value> {
        // Reuse the record reader's no-follow, regular-file checks, including FIFOs.
        let file = crate::records::open_record(path)?;
        let mut bytes = Vec::new();
        file.take(1024 * 1024 + 1).read_to_end(&mut bytes)?;
        if bytes.len() > 1024 * 1024 {
            return Err(std::io::Error::other("verdict too large"));
        }
        Ok(serde_json::from_slice(&bytes)?)
    };
    read().map_err(|_| refused("round_verdict_invalid"))
}
