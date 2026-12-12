//! Deterministic planning of review scopes over measured Git patches.
#[path = "review_part_hunks.rs"]
mod hunks;
use hunks::{fragments, Fragment};

use super::{
    check_prompt_limit, diff_cap, escape_payload, format_review_prompt, group_banner,
    leg_max_request_tokens, oversized_reason, top_level_dir, valid_diff_path,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewHunk {
    pub paths: Vec<String>,
    pub patch_start: usize,
    pub patch_end: usize,
    pub changed_lines: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewPart {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub dependency_digest: String,
    pub paths: Vec<String>,
    pub hunks: Vec<ReviewHunk>,
    pub changed_lines: usize,
    pub file_count: usize,
    pub digest: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewManifest {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub criteria_digest: String,
    pub base: String,
    pub head: String,
    pub parts: Vec<ReviewPart>,
}

impl ReviewManifest {
    /// Bind the ordered parts to the exact Git range.
    pub fn digest(&self) -> String {
        digest(&serde_json::to_vec(self).expect("review manifest serializes"))
    }
}

pub struct MeasuredPatch {
    pub paths: Vec<String>,
    pub bytes: Vec<u8>,
    pub item: Option<String>,
    pub generated: bool,
}

pub struct ReviewPlan {
    pub manifest: ReviewManifest,
    /// Byte-exact evidence in the same order as the manifest's parts.
    pub patches: Vec<Vec<u8>>,
}

#[derive(Clone, Copy)]
pub struct ReviewLimits {
    pub max_changed_lines: usize,
    pub max_files: usize,
    pub max_patch_bytes: usize,
    pub max_attempts_per_part: usize,
}

impl ReviewLimits {
    /// Read the policy and the selected leg's overrides.
    pub fn from_policy(policy: &Value, leg: &Value) -> Self {
        let overrides = leg["id"]
            .as_str()
            .map_or(&Value::Null, |id| &policy["legs"][id]);
        let limit = |name: &str, default| {
            [&overrides[name], &policy[name]]
                .into_iter()
                .find_map(|value| usize::try_from(value.as_u64()?).ok().filter(|n| *n > 0))
                .unwrap_or(default)
        };
        Self {
            max_changed_lines: limit("max_changed_lines", 400),
            max_files: limit("max_files", 12),
            max_patch_bytes: limit("max_patch_bytes", diff_cap(leg)).min(diff_cap(leg)),
            max_attempts_per_part: limit("max_attempts_per_part", 3),
        }
    }

    /// Apply the tightest budget of two eligible legs to the same manifest.
    pub fn restrict(self, other: Self) -> Self {
        Self {
            max_changed_lines: self.max_changed_lines.min(other.max_changed_lines),
            max_files: self.max_files.min(other.max_files),
            max_patch_bytes: self.max_patch_bytes.min(other.max_patch_bytes),
            max_attempts_per_part: self.max_attempts_per_part.min(other.max_attempts_per_part),
        }
    }
}

/// Hash exact patch bytes or serialized manifest fields.
pub fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn payload(group: &[Fragment<'_>]) -> Vec<u8> {
    let mut result = Vec::new();
    let mut previous = None;
    for fragment in group {
        let path = fragment.file.paths.as_slice();
        fragment.append(&mut result, previous != Some(path));
        previous = Some(path);
    }
    result
}

/// Count bytes as they will be written, including only one header per consecutive file.
fn payload_size(group: &[Fragment<'_>]) -> usize {
    let mut previous = None;
    group
        .iter()
        .map(|fragment| {
            let path = fragment.file.paths.as_slice();
            let size = fragment.byte_len(previous != Some(path));
            previous = Some(path);
            size
        })
        .sum()
}

fn metrics(group: &[Fragment<'_>]) -> (usize, usize) {
    let counted = group.iter().filter(|item| !item.exempt());
    (
        counted.clone().map(|item| item.changed_lines).sum(),
        counted
            .map(|item| item.file.paths.as_slice())
            .collect::<BTreeSet<_>>()
            .len(),
    )
}

fn paths(group: &[Fragment<'_>]) -> Vec<String> {
    group
        .iter()
        .flat_map(|item| item.file.paths.iter())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .cloned()
        .collect()
}

fn affinity(path: &str) -> &str {
    let stem = path.rsplit_once('.').map_or(path, |(stem, _)| stem);
    stem.strip_suffix("_tests")
        .or_else(|| stem.strip_suffix("_test"))
        .unwrap_or(stem)
}

#[allow(clippy::too_many_arguments)]
/// Build a manifest for a pinned range. Inline-specific limits are applied after the size limits.
pub fn plan_review_parts<'a>(
    base: &str,
    head: &str,
    files: &'a [MeasuredPatch],
    limits: ReviewLimits,
    leg: &Value,
    prompt: &str,
    inline: bool,
    mandatory: bool,
) -> Result<ReviewPlan, String> {
    if limits.max_changed_lines == 0 || limits.max_files == 0 || limits.max_patch_bytes == 0 {
        return Err("review part limits must be positive".into());
    }
    let by_item = files.iter().all(|file| file.item.is_some());
    let mut units: BTreeMap<_, BTreeMap<_, Vec<_>>> = BTreeMap::new();
    let mut auxiliary = Vec::new();
    let mut ordered: Vec<_> = files.iter().collect();
    ordered.sort_by_key(|file| &file.paths);
    for file in ordered {
        let path = file.paths.last().ok_or("review patch has no path")?;
        if !file.paths.iter().all(|path| valid_diff_path(path)) {
            return Err("invalid review path".into());
        }
        let fragments = fragments(file, limits)?;
        if fragments[0].exempt() {
            auxiliary.extend(fragments);
        } else {
            let (key, subgroup) = if by_item {
                (file.item.as_deref().unwrap(), "")
            } else {
                (top_level_dir(path), affinity(path))
            };
            units
                .entry(key)
                .or_default()
                .entry(subgroup)
                .or_default()
                .extend(fragments);
        }
    }
    let estimate = units
        .values()
        .flat_map(BTreeMap::values)
        .map(Vec::len)
        .sum::<usize>()
        + auxiliary.len();
    let fits = |group: &[Fragment<'_>]| {
        let (lines, files) = metrics(group);
        if lines > limits.max_changed_lines
            || files > limits.max_files
            || payload_size(group) > limits.max_patch_bytes
        {
            return false;
        }
        if !inline {
            return true;
        }
        let bytes = payload(group);
        bytes.len() <= diff_cap(leg)
            && check_prompt_limit(
                &format_review_prompt(
                    prompt,
                    mandatory,
                    Some(&group_banner(estimate, estimate, &paths(group))),
                    &escape_payload(&bytes),
                ),
                leg,
            )
            .is_ok()
    };
    let mut groups = Vec::new();
    let mut current = Vec::new();
    let mut append = |mut unit: Vec<Fragment<'a>>| {
        let previous = current.len();
        current.append(&mut unit);
        if !fits(&current) {
            let next = current.split_off(previous);
            if !current.is_empty() {
                groups.push(std::mem::take(&mut current));
            }
            if !fits(&next) {
                let path = next
                    .first()
                    .and_then(|item| item.file.paths.last())
                    .map(String::as_str);
                return Err(oversized_reason(
                    limits.max_patch_bytes,
                    leg_max_request_tokens(leg),
                    path,
                ));
            }
            current = next;
        }
        Ok(())
    };
    for subgroups in units.into_values() {
        let dir: Vec<_> = subgroups.values().flatten().cloned().collect();
        if fits(&dir) {
            append(dir)?;
        } else {
            for subgroup in subgroups.into_values() {
                if fits(&subgroup) {
                    append(subgroup)?;
                } else {
                    for fragment in subgroup {
                        append(vec![fragment])?;
                    }
                }
            }
        }
    }
    if fits(&auxiliary) && !auxiliary.is_empty() {
        append(auxiliary)?;
    } else {
        for fragment in auxiliary {
            append(vec![fragment])?;
        }
    }
    if !current.is_empty() {
        groups.push(current);
    }
    let mut patches = Vec::new();
    let parts = groups
        .into_iter()
        .map(|group| {
            let bytes = payload(&group);
            let (changed_lines, file_count) = metrics(&group);
            let part = ReviewPart {
                name: None,
                dependency_digest: String::new(),
                paths: paths(&group),
                hunks: group
                    .iter()
                    .map(|item| ReviewHunk {
                        paths: item.file.paths.clone(),
                        patch_start: item.start,
                        patch_end: item.end,
                        changed_lines: item.changed_lines,
                    })
                    .collect(),
                changed_lines,
                file_count,
                digest: digest(&bytes),
            };
            patches.push(bytes);
            part
        })
        .collect();
    Ok(ReviewPlan {
        manifest: ReviewManifest {
            criteria_digest: String::new(),
            base: base.into(),
            head: head.into(),
            parts,
        },
        patches,
    })
}
