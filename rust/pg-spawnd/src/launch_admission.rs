//! Enforce native writer item membership and exclusive ownership of review output.
use pg_spawnd::lane_guard::{self, Refusal};
use pg_worker_core::{lockfile, run::record::normalize_item_key};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

/// Refuse a plain brief that names unadmitted keys or a launch with no assigned keys.
pub(crate) fn check_items(prompt: &str, assigned: &[String]) -> Result<(), Refusal> {
    let mut missing = BTreeSet::new();
    if pg_spawnd::batch_writer_brief::typed_keys(prompt).is_none() {
        for line in prompt.lines() {
            let line = line.trim_start_matches(|ch: char| ch.is_whitespace() || ch == '#');
            let numbered = line.trim_start_matches(|ch: char| ch.is_ascii_digit());
            let line = if numbered.len() < line.len() {
                numbered
                    .strip_prefix(". ")
                    .or_else(|| numbered.strip_prefix(") "))
                    .unwrap_or(line)
            } else {
                line.strip_prefix("- ")
                    .or_else(|| line.strip_prefix("* "))
                    .unwrap_or(line)
            };
            let Some((label, rest)) = line.split_once(':') else {
                continue;
            };
            if !matches!(
                label
                    .trim_matches(|ch: char| ch.is_whitespace() || ch == '*')
                    .to_ascii_lowercase()
                    .as_str(),
                "item"
                    | "items"
                    | "item key"
                    | "item keys"
                    | "plan item"
                    | "plan items"
                    | "plan-item"
                    | "key"
                    | "keys"
            ) {
                continue;
            }
            for token in rest.split(|c: char| c.is_whitespace() || [',', ';', '|'].contains(&c)) {
                let token = token.strip_suffix('.').unwrap_or(token);
                let key = token
                    .trim_matches(['\'', '"', '`', '*', '(', ')'])
                    .trim_end_matches('.');
                if lane_guard::valid_key(key) {
                    let key = normalize_item_key(key);
                    if !assigned.contains(&key) {
                        missing.insert(key);
                    }
                }
            }
        }
    }
    let detail = if !missing.is_empty() {
        format!(
            "unassigned keys: {}",
            missing.into_iter().collect::<Vec<_>>().join(", ")
        )
    } else if assigned.is_empty() {
        "the brief and card name no item key".into()
    } else {
        return Ok(());
    };
    Err(Refusal {
        code: "no_admitted_item",
        message: format!(
            "no_admitted_item: no admitted item: use Plan item: <key> lines ({detail})"
        ),
    })
}

/// Show card-only keys in the prompt; the gate uses the admissions in the record.
pub(crate) fn show_assigned(brief: &mut String, assigned: &Value) {
    let shown = lane_guard::item_keys(brief);
    for key in assigned
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        if !shown.iter().any(|known| known == key) {
            brief.push_str(&format!("\nPlan item: {key}\n"));
        }
    }
}

/// Resolve the existing prefix so symlink aliases to a not-yet-created directory agree.
pub(crate) fn directory_identity(path: &Path) -> PathBuf {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    for ancestor in path.ancestors() {
        if let Ok(real) = ancestor.canonicalize() {
            return real
                .join(path.strip_prefix(ancestor).expect("ancestor prefix"))
                .components()
                .fold(PathBuf::new(), |mut root, part| {
                    if part == std::path::Component::ParentDir {
                        root.pop();
                    } else {
                        root.push(part);
                    }
                    root
                });
        }
    }
    path
}

/// Check existing live records for legacy supervisors that did not lock their review directory.
pub(crate) fn check_review_dir(
    state: &Path,
    path: &Path,
    own: Option<&str>,
) -> Result<(), Refusal> {
    let path = directory_identity(path);
    for (run, record) in lane_guard::scan_runs(state).records {
        if own != Some(run.as_str())
            && record["review_dir"]
                .as_str()
                .is_some_and(|dir| directory_identity(Path::new(dir)) == path)
        {
            return Err(Refusal {
                code: "review_dir_in_use",
                message: format!(
                    "review_dir_in_use: {} is used by live run {run}",
                    path.display()
                ),
            });
        }
    }
    Ok(())
}

/// Hold an exclusive lock without creating the review directory before Git creates the worktree.
pub(crate) fn claim_review_dir(
    state: &Path,
    path: &Path,
    run: &str,
) -> Result<lockfile::LockGuard, String> {
    check_review_dir(state, path, Some(run)).map_err(|refusal| refusal.message)?;
    let identity = directory_identity(path);
    let digest = Sha256::digest(identity.as_os_str().as_encoded_bytes());
    let locks = state.join("review-dir-locks");
    fs::create_dir_all(&locks).map_err(|e| format!("review directory lock unavailable: {e}"))?;
    lockfile::try_lock(&locks.join(format!("{digest:x}")))
        .map_err(|e| format!("review directory lock unavailable: {e}"))?
        .ok_or_else(|| {
            format!(
                "review_dir_in_use: {} is locked by another writer",
                path.display()
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A plain Plan item declaration cannot hide another unadmitted item label.
    #[test]
    fn alpha_regression_mixed_item_labels_are_checked() {
        for line in [
            "Item: demo:UNASSIGNED",
            "## Items: demo:UNASSIGNED",
            "1. Item: demo:UNASSIGNED",
            "1) Item: demo:UNASSIGNED",
            "**Item:** demo:UNASSIGNED",
            "plan item: demo:UNASSIGNED",
            "Item Key: demo:UNASSIGNED",
            "**Plan item:** demo:UNASSIGNED",
            "Item: (demo:UNASSIGNED)",
        ] {
            let prompt = format!("Plan item: demo:ADMITTED\n{line}");
            let refusal = check_items(&prompt, &["demo:ADMITTED".into()]).unwrap_err();
            assert!(refusal.message.contains("demo:UNASSIGNED"), "{line}");
        }
    }

    /// Directory ownership releases on exit and excludes another supervisor in the same state.
    #[test]
    fn review_directory_lock_excludes_other_supervisors_until_released() {
        let state = tempfile::tempdir().unwrap();
        let review = state.path().join("new/reviews");
        let owner = claim_review_dir(state.path(), &review, "run-owner").unwrap();
        assert!(!review.exists());
        assert!(
            matches!(claim_review_dir(state.path(), &review, "run-next"),
            Err(error) if error.starts_with("review_dir_in_use:"))
        );
        drop(owner);
        assert!(claim_review_dir(state.path(), &review, "run-next").is_ok());
    }
}
