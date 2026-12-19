//! Verify split review receipts before publishing approval for the reviewed head.
use crate::{
    atomic,
    review::{ReviewArgs, SeatOutcome},
    review_git::ResolvedRange,
};
use pg_worker_core::review_split::{
    compact_receipt, validate_review_join_with_families, SeatVerdict,
};
use serde_json::Value;
use std::{collections::BTreeSet, fs, path::Path};

/// Bind a split approval to its comparison base and validate its exact-head witnesses.
fn validate_approval(
    group: &Value,
    base: &str,
    head: &str,
    writers: &[String],
) -> Result<(SeatVerdict, BTreeSet<String>), String> {
    if group["manifest"]["base"] != base {
        return Err("split review has a different comparison base".into());
    }
    validate_review_join_with_families(group, head, writers)
}

/// Preserve the batch approval footer and publish the joined witness beside it.
pub(crate) fn write_approval(
    args: &ReviewArgs,
    resolved: &ResolvedRange,
    writers: &[String],
    group: &Value,
) -> Result<i32, String> {
    if args.dry_run {
        if group["status"] != "dry_run" {
            return Err("split review supervisor returned no dry-run plan".into());
        }
        println!("{group}");
        return Ok(0);
    }
    if group["verdict"] == "NOREVIEW" {
        println!("{group}");
        return Ok(1);
    }
    if validate_approval(group, &resolved.base_sha, &resolved.head_sha, writers)?.0
        != SeatVerdict::Pass
    {
        println!("{group}");
        return Ok(1);
    }
    if args.advisory() {
        println!(
            "REVIEW head={} verdict=PASS approval=none",
            resolved.head_sha
        );
        return Ok(0);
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

/// Render the exact-head approval with its observed seat results.
pub fn format_approval(
    base_sha: &str,
    head_sha: &str,
    item: Option<&str>,
    families: &[String],
    outcomes: &[SeatOutcome],
) -> String {
    let mut lines = vec![
        format!("ITEM: {}", item.unwrap_or("none")),
        format!("BASE: {base_sha}"),
        format!("WRITER_FAMILIES: {}", families.join(",")),
    ];
    for s in outcomes {
        let v_str = s.verdict.map(SeatVerdict::as_str).unwrap_or("MISSING");
        let reviewer = s
            .reviewer
            .as_deref()
            .map_or_else(String::new, |name| format!(" reviewer={name}"));
        lines.push(format!(
            "SEAT {}/{} run={} status={} exit={} leg={} family={} verdict={} test_gaming={} harness={} files_read={:?} paths={}{reviewer}",
            s.index,
            s.total,
            s.run_id,
            s.status,
            s.exit_code,
            s.leg,
            s.family,
            v_str,
            s.test_gaming.as_str(),
            s.harness,
            s.files_read.as_deref().unwrap_or("none"),
            s.paths_summary
        ));
    }
    lines.push(format!("HEAD: {head_sha}"));
    lines.push("VERDICT: PASS".to_owned());
    lines.push(String::new());
    lines.join("\n")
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

/// Read reviewer families from ordinary approval seats or a validated split receipt.
pub(crate) fn approval_families(
    path: &Path,
    text: &str,
    base: &str,
    head: &str,
) -> Result<BTreeSet<String>, String> {
    let field = |prefix: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(prefix).map(str::trim))
    };
    let writers: Vec<String> = field("WRITER_FAMILIES:")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|family| !family.is_empty())
        .map(str::to_owned)
        .collect();
    if field("HEAD:") != Some(head) || field("VERDICT:") != Some("PASS") || writers.is_empty() {
        return Err("approval must record a PASS of that head and its writer families".into());
    }

    let mut seats = text
        .lines()
        .filter(|line| line.starts_with("SEAT "))
        .peekable();
    if seats.peek().is_none() {
        let receipt = read_approval(&path.with_extension("joined.json"))
            .map_err(|error| format!("joined review receipt: {error}"))?;
        let (verdict, families) = validate_approval(&receipt, base, head, &writers)?;
        return if verdict == SeatVerdict::Pass {
            Ok(families)
        } else {
            Err("joined review receipt lacks independent acceptance".into())
        };
    }
    let value = |line: &str, key: &str| {
        line.split_whitespace()
            .find_map(|word| word.strip_prefix(key).map(str::to_owned))
    };
    Ok(seats
        .filter(|line| value(line, "verdict=").as_deref() == Some("PASS"))
        .filter_map(|line| value(line, "family="))
        .filter(|family| !family.is_empty() && family != "unknown" && !writers.contains(family))
        .collect())
}
