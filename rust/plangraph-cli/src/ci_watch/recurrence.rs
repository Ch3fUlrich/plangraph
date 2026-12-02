use super::{atomic, Result};
use serde_json::Value;
use std::{fs, path::Path};

/// The scan lock serializes writers. An artifact occurrence's ID and evidence commit together.
pub(super) fn record(dir: &Path, row: &Value, occurrence: Option<&str>) -> Result<bool> {
    let path = dir.join("recurrences.jsonl");
    let mut bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e.to_string()),
    };
    if let Some(id) = occurrence {
        for line in bytes
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
        {
            let previous: Value =
                serde_json::from_slice(line).map_err(|_| "invalid recurrence ledger")?;
            if previous["occurrence"] == id {
                return Ok(false);
            }
        }
    }
    serde_json::to_writer(&mut bytes, row).map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    atomic::write(&path, &bytes).map_err(|e| e.to_string())?;
    Ok(true)
}
