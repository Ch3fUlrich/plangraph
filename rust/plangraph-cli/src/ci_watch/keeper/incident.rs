use super::{refusal_message, Http, Result};
use serde_json::Value;
use std::collections::BTreeMap;

impl Http {
    /// Append one Keeper incident using the authenticated client shared with item creation.
    pub(crate) fn incident(&self, key: &str, text: &str) -> Result<()> {
        let mut response = self
            .agent
            .post(format!("{}/v1/incident", self.base))
            .header("Authorization", format!("Bearer {}", self.token))
            .config()
            .http_status_as_error(false)
            .build()
            .send_json(serde_json::json!({"key":key,"text":text}))
            .map_err(|_| "keeper incident request failed".to_owned())?;
        let status = response.status();
        let answer: Value = response
            .body_mut()
            .read_json()
            .map_err(|_| format!("invalid keeper incident response (HTTP {status})"))?;
        if !status.is_success() {
            return Err(refusal_message(status.as_u16(), &answer));
        }
        if answer["key"] != key || answer["text"] != text {
            return Err("keeper incident reply did not confirm the key and note".into());
        }
        Ok(())
    }

    /// Return the incident counts in one narrow Keeper snapshot.
    pub(crate) fn incident_counts(&self) -> Result<BTreeMap<String, u32>> {
        let mut response = self
            .agent
            .get(format!("{}/v1/snapshot", self.base))
            .query("fmt", "json")
            .query("blocks", "items")
            .query("fields", "incidents")
            .header("Authorization", format!("Bearer {}", self.token))
            .call()
            .map_err(|_| "keeper incident counts unavailable".to_owned())?;
        let data: Value = response
            .body_mut()
            .read_json()
            .map_err(|_| "invalid keeper snapshot".to_owned())?;
        data["items"]
            .as_array()
            .ok_or("keeper snapshot missing items")?
            .iter()
            .map(|item| {
                let key = item["key"]
                    .as_str()
                    .ok_or("keeper snapshot missing item key")?;
                Ok((key.to_owned(), incident_count(item)?))
            })
            .collect()
    }
}

/// Keeper omits the incidents field when the item has no incidents.
pub(crate) fn incident_count(item: &Value) -> Result<u32> {
    match item.get("incidents") {
        None => Ok(0),
        Some(rows) => rows
            .as_array()
            .and_then(|rows| u32::try_from(rows.len()).ok())
            .ok_or_else(|| "invalid keeper incidents".to_owned()),
    }
}
