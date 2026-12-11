//! Verify split review receipts before publishing approval for the reviewed head.
use crate::{
    atomic,
    review::{format_approval, ReviewArgs},
    review_git::ResolvedRange,
};
use pg_worker_core::review_split::{compact_receipt, validate_review_join, SeatVerdict};
use serde_json::Value;
use std::{fs, path::Path};

/// Preserve the batch approval footer and publish the joined witness beside it.
pub(crate) fn write_approval(
    args: &ReviewArgs,
    resolved: &ResolvedRange,
    writers: &[String],
    group: &Value,
) -> Result<i32, String> {
    if args.dry_run {
        println!("{group}");
        return Ok(0);
    }
    if group["manifest"]["base"] != resolved.base_sha {
        return Err("split review has a different comparison base".into());
    }
    if validate_review_join(group, &resolved.head_sha, writers)? != SeatVerdict::Pass {
        println!("{group}");
        return Ok(1);
    }
    let path = args.approval.clone().unwrap_or_else(|| {
        resolved
            .git_common_dir
            .join("reviews")
            .join(format!("approval-{}.txt", resolved.head_sha))
    });
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let approval = format_approval(
        &resolved.base_sha,
        &resolved.head_sha,
        args.item.as_deref(),
        writers,
        &[],
    );
    let receipt = serde_json::to_vec(&compact_receipt(group)).map_err(|error| error.to_string())?;
    atomic::write(&path.with_extension("joined.json"), &receipt)
        .map_err(|error| error.to_string())?;
    atomic::write(&path, approval.as_bytes()).map_err(|error| error.to_string())?;
    println!(
        "REVIEW head={} verdict=PASS approval={}",
        resolved.head_sha,
        path.display()
    );
    Ok(0)
}

/// Read a compact join from a review directory without treating raw part results as approval.
pub(crate) fn read_approval(path: &Path) -> Result<Value, String> {
    let meta = fs::symlink_metadata(path).map_err(|error| error.to_string())?;
    if !meta.is_file() || meta.len() > 8 * 1024 * 1024 {
        return Err("invalid joined review answer file".into());
    }
    let bytes = fs::read(path).map_err(|error| error.to_string())?;
    serde_json::from_slice(&bytes)
        .map_err(|error| format!("invalid joined review receipt: {error}"))
}
