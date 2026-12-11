//! Publish one legacy-compatible integration witness after the joined receipt passes.
use crate::errors::ToolError;
use pg_worker_core::run::{record::run_dir, record_io::atomic_write_private};
use serde_json::{json, Value};
use std::path::Path;

/// Release only the integration anchor, preserving its original review verdict and witness.
pub(crate) fn publish_anchor(state: &Path, group: &Value) -> Result<(), ToolError> {
    let fail = |message: &str| ToolError::Internal(message.into());
    let anchor = group["receipt_run_id"]
        .as_str()
        .ok_or_else(|| fail("joined approval has no integration anchor"))?;
    let run_ids: Vec<_> = group["seats"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|seat| seat["run_id"].as_str())
        .collect();
    let mut record = crate::records::read_record(state, &json!(anchor))?;
    if record["review_group"]["name"] != "integration"
        || record["review_group"]["manifest_digest"] != group["manifest_digest"]
        || record["head_sha"] != group["manifest"]["head"]
        || record["run_id"] != anchor
    {
        return Err(fail(
            "integration anchor does not match the proven review manifest",
        ));
    }
    let fields = record
        .as_object_mut()
        .ok_or_else(|| fail("invalid integration seat record"))?;
    fields.remove("spawn_pin");
    fields.insert(
        "review_join".into(),
        json!({
            "head":group["manifest"]["head"],"manifest_digest":group["manifest_digest"],
            "seat_run_ids":run_ids,
        }),
    );
    let path = run_dir(state, anchor)
        .map_err(|_| fail("invalid integration anchor run"))?
        .join("record.json");
    atomic_write_private(&path, record.to_string().as_bytes())
        .map_err(|_| fail("could not publish integration witness"))
}
