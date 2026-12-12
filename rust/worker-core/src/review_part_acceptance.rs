//! Require independently served verdicts for every pinned manifest scope.
use super::{ReviewManifest, SeatVerdict};
use crate::run::record::valid_run_id;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// The required review slots, with primary legs first and their permitted substitutes next.
pub const REQUIRED_LEGS: [(&[&str], &[&str]); 2] = [
    (
        &["opencode-go-muse-ember", "opencode-meta-muse-ember"],
        &["muse"],
    ),
    (
        &["opencode-go-subq-savant", "opencode-go-deepseek-v4-flash"],
        &["subq", "deepseek"],
    ),
];

/// Primary family names identify the two slots in the joined review matrix.
pub const REQUIRED_PART_FAMILIES: [&str; 2] = [REQUIRED_LEGS[0].1[0], REQUIRED_LEGS[1].1[0]];

/// Scope identity for one witnessed seat in a joined review.
#[derive(Clone, Debug)]
pub struct PartVote<'a> {
    pub run: &'a str,
    pub head: &'a str,
    pub family: &'a str,
    pub manifest_digest: &'a str,
    pub patch_digest: &'a str,
    pub index: usize,
    pub verdict: SeatVerdict,
}

impl<'a> PartVote<'a> {
    /// Read bound scope from a run record after its completion witness is verified.
    pub fn from_record(record: &'a Value, family: &'a str, verdict: SeatVerdict) -> Option<Self> {
        let group = &record["review_group"];
        Some(Self {
            run: record["run_id"].as_str()?,
            head: group["head"].as_str()?,
            family,
            manifest_digest: group["manifest_digest"].as_str()?,
            patch_digest: group["patch_digest"].as_str()?,
            index: usize::try_from(group["index"].as_u64()?)
                .ok()?
                .checked_sub(1)?,
            verdict,
        })
    }
}

/// Evaluate exact family-by-part coverage, with one unique witnessed run per slot.
pub fn joined_part_verdict<'a>(
    manifest: &ReviewManifest,
    expected_head: &str,
    required: &[&str],
    votes: impl IntoIterator<Item = PartVote<'a>>,
) -> Result<SeatVerdict, String> {
    let families: BTreeSet<_> = required.iter().copied().collect();
    if expected_head != manifest.head
        || manifest.parts.len() < 2
        || families.len() != required.len()
        || families.len() < 2
    {
        return Err("invalid split review range or required families".into());
    }
    let digest = manifest.digest();
    let mut runs = BTreeSet::new();
    let mut matrix = BTreeMap::new();
    for vote in votes {
        if vote.head != manifest.head
            || vote.manifest_digest != digest
            || !families.contains(vote.family)
            || !valid_run_id(vote.run)
            || !runs.insert(vote.run)
            || !manifest
                .parts
                .get(vote.index)
                .is_some_and(|part| part.digest == vote.patch_digest)
            || matrix
                .insert((vote.family, vote.index), vote.verdict)
                .is_some()
        {
            return Err("split review witness does not match a unique manifest slot".into());
        }
    }
    if matrix
        .values()
        .any(|verdict| *verdict == SeatVerdict::RequestChanges)
    {
        return Ok(SeatVerdict::RequestChanges);
    }
    if matrix.len() != families.len() * manifest.parts.len() {
        return Ok(SeatVerdict::Pending);
    }
    if matrix.values().all(|verdict| *verdict == SeatVerdict::Pass) {
        Ok(SeatVerdict::Pass)
    } else {
        Ok(SeatVerdict::Fail)
    }
}

/// Verify a joined transport receipt using the actual terminal review records.
pub fn validate_review_join(
    group: &Value,
    head: &str,
    writers: &[String],
) -> Result<SeatVerdict, String> {
    let manifest: ReviewManifest = serde_json::from_value(group["manifest"].clone())
        .map_err(|_| "split review manifest missing or malformed")?;
    if !manifest
        .parts
        .iter()
        .any(|part| part.name.as_deref() == Some("integration"))
    {
        return Err("split review manifest has no integration scope".into());
    }
    if group["manifest_digest"].as_str() != Some(&manifest.digest()) {
        return Err("split review manifest digest differs".into());
    }
    let records = group["seats"]
        .as_array()
        .ok_or("split review witnesses missing")?;
    let mut votes = Vec::new();
    for record in records {
        if record["status"] != "completed" || record["exit_code"] != 0 || record["role"] != "review"
        {
            continue;
        }
        let family = record["served_family"]
            .as_str()
            .ok_or("split review has no serving family")?;
        let seen = record["head_sha"]
            .as_str()
            .ok_or("split review has no witnessed head")?;
        if writers.iter().any(|writer| writer == family)
            || record["chosen_leg"]["family"] != family
            || record["served_model_mismatch"] == true
            || !record["served_model"]
                .as_str()
                .is_some_and(|model| !model.is_empty() && model != "unwitnessed")
            || record["witness_kind"] != "response-side-gateway-call-log"
        {
            return Err("split review serving witness is invalid".into());
        }
        let text = crate::review_text::record_answer(record).unwrap_or_default();
        let verdict = super::parse_verdict_text(&text).unwrap_or(SeatVerdict::Pending);
        if verdict == SeatVerdict::Pass
            && (!super::has_files_read(&text)
                || super::parse_head_line_text(&text).as_deref() != Some(seen)
                || super::parse_test_gaming_text(&text) != super::TestGaming::No)
        {
            return Err("split review accepted without exact-head review evidence".into());
        }
        let slot = REQUIRED_LEGS
            .iter()
            .find_map(|(legs, families)| {
                (families[0] == family
                    || (families.get(1) == Some(&family) && record["chosen_leg"]["id"] == legs[1]))
                    .then_some(families[0])
            })
            .ok_or("split review serving family has no required slot")?;
        let mut vote = PartVote::from_record(record, slot, verdict)
            .ok_or("split review scope binding missing")?;
        if vote.head != seen {
            return Err("split review scope and witness heads differ".into());
        }
        if seen != head {
            let proof = group["reused"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|proof| proof["run_id"] == vote.run)
                .ok_or("split review is missing its prior witness provenance")?;
            let prior: ReviewManifest = serde_json::from_value(proof["manifest"].clone())
                .map_err(|_| "split review prior manifest is malformed")?;
            let current_index = proof["index"]
                .as_u64()
                .and_then(|index| usize::try_from(index).ok())
                .and_then(|index| index.checked_sub(1))
                .ok_or("invalid reused part index")?;
            let old = prior.parts.get(vote.index).ok_or("missing original part")?;
            let new = manifest
                .parts
                .get(current_index)
                .ok_or("missing destination part")?;
            if prior.head != seen
                || prior.digest() != vote.manifest_digest
                || old.digest != vote.patch_digest
                || verdict != SeatVerdict::Pass
                || !reusable(&prior, old, &manifest, new)
            {
                return Err("split review reuse differs in patch, callers or criteria".into());
            }
            vote.head = head;
            vote.index = current_index;
            vote.manifest_digest = group["manifest_digest"]
                .as_str()
                .ok_or("split review digest missing")?;
        }
        votes.push(vote);
    }
    joined_part_verdict(&manifest, head, &REQUIRED_PART_FAMILIES, votes)
}

/// Persist a reviewed group in the spawner state, keyed by the exact reviewed head.
pub fn publish_review_join(
    state: &std::path::Path,
    group: &Value,
    head: &str,
) -> Result<(), String> {
    if validate_review_join(group, head, &[])? != SeatVerdict::Pass {
        return Err("split review lacks independent acceptance".into());
    }
    let path = receipt_path(state, head)?;
    let bytes = serde_json::to_vec(&compact_receipt(group)).map_err(|error| error.to_string())?;
    crate::run::record_io::atomic_write_private(&path, &bytes).map_err(|error| error.to_string())
}

/// Reload, but never implicitly approve, the compact receipt for a reviewed head.
pub fn read_review_join(state: &std::path::Path, head: &str) -> Result<Option<Value>, String> {
    let path = receipt_path(state, head)?;
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|error| error.to_string()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

/// Save immutable evidence from a fix round even when one part requested changes.
pub fn save_review_history(
    state: &std::path::Path,
    group: &Value,
    head: &str,
) -> Result<(), String> {
    let path = receipt_path(state, head)?.with_extension("history.json");
    let bytes = serde_json::to_vec(&compact_receipt(group)).map_err(|error| error.to_string())?;
    crate::run::record_io::atomic_write_private(&path, &bytes).map_err(|error| error.to_string())
}

/// Read earlier scoped witnesses for comparison with the new manifest.
pub fn read_review_history(state: &std::path::Path, head: &str) -> Result<Option<Value>, String> {
    let path = receipt_path(state, head)?.with_extension("history.json");
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|error| error.to_string()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

fn receipt_path(state: &std::path::Path, head: &str) -> Result<std::path::PathBuf, String> {
    if !crate::lane_delete::valid_sha(head) {
        return Err("invalid split review head".into());
    }
    Ok(state
        .join("review-parts")
        .join(format!("joined-{head}.json")))
}

/// Keep the full manifest and witnessed seat identities alongside succinct verdict evidence.
pub fn compact_receipt(group: &Value) -> Value {
    let seats: Vec<_> = group["seats"].as_array().into_iter().flatten().map(|seat| {
        let text = crate::review_text::record_answer(seat).unwrap_or_default();
        let evidence = serde_json::json!({
            "files_read": super::files_read_text(&text),
            "verdict": super::parse_verdict_text(&text).map(SeatVerdict::as_str),
        });
        serde_json::json!({
            "run_id": seat["run_id"], "head_sha": seat["head_sha"], "host":seat["host"],
            "role": seat["role"], "status":seat["status"], "exit_code":seat["exit_code"],
            "review_group":seat["review_group"], "chosen_leg":seat["chosen_leg"],
            "served_family":seat["served_family"], "served_model":seat["served_model"],
            "served_model_mismatch":seat["served_model_mismatch"],
            "witness_kind":seat["witness_kind"], "review_replay_digest":seat["review_replay_digest"],
            "item_key":seat["item_key"], "started":seat["started"], "ended":seat["ended"],
            "stdout_tail":format!("HEAD: {}\nFILES READ: {}\nTEST-GAMING: {}\nVERDICT: {}\n",
                super::parse_head_line_text(&text).unwrap_or_default(),
                evidence["files_read"].as_str().unwrap_or("none"),
                super::parse_test_gaming_text(&text).as_str(),
                evidence["verdict"].as_str().unwrap_or("PENDING")),
        })
    }).collect();
    serde_json::json!({
        "seat_group":group["seat_group"], "manifest":group["manifest"], "manifest_digest":group["manifest_digest"],
        "receipt_run_id":group["receipt_run_id"], "seats":seats, "reused":group["reused"],
    })
}

/// Find a compatible review of a part without changing the old run or its scope.
pub fn reusable_part_receipts(current: &ReviewManifest, prior: &Value) -> Vec<Value> {
    let Ok(previous) = serde_json::from_value::<ReviewManifest>(prior["manifest"].clone()) else {
        return Vec::new();
    };
    if current.base != previous.base
        || current.criteria_digest.is_empty()
        || current.criteria_digest != previous.criteria_digest
    {
        return Vec::new();
    }
    let digest = previous.digest();
    let mut reused = Vec::new();
    for record in prior["seats"].as_array().into_iter().flatten() {
        if record["status"] != "completed"
            || record["exit_code"] != 0
            || super::parse_verdict_text(record["stdout_tail"].as_str().unwrap_or(""))
                != Some(SeatVerdict::Pass)
            || record["review_group"]["manifest_digest"] != digest
        {
            continue;
        }
        let Some(index) = record["review_group"]["index"]
            .as_u64()
            .and_then(|index| usize::try_from(index).ok())
            .and_then(|index| index.checked_sub(1))
        else {
            continue;
        };
        let Some(older) = previous.parts.get(index) else {
            continue;
        };
        if older.hunks.is_empty() || older.dependency_digest.is_empty() {
            continue;
        }
        if let Some(index) = current
            .parts
            .iter()
            .position(|part| reusable(&previous, older, current, part))
        {
            reused.push(
                serde_json::json!({"run_id":record["run_id"],"index":index+1,
                "manifest":previous,"record":record}),
            );
        }
    }
    reused
}

fn reusable(
    old_manifest: &ReviewManifest,
    old: &super::ReviewPart,
    new_manifest: &ReviewManifest,
    new: &super::ReviewPart,
) -> bool {
    old_manifest.base == new_manifest.base
        && !new_manifest.criteria_digest.is_empty()
        && old_manifest.criteria_digest == new_manifest.criteria_digest
        && !old.hunks.is_empty()
        && old.paths == new.paths
        && old.digest == new.digest
        && !new.dependency_digest.is_empty()
        && old.dependency_digest == new.dependency_digest
}

#[cfg(test)]
#[path = "review_part_acceptance_tests.rs"]
mod tests;
