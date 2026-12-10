//! Speculative next-train build and land admission (TRAIN-SPECULATIVE-NEXT).
//!
//! A candidate train built with `--on <predecessor>` branches from the predecessor's pushed head
//! instead of `main`'s tip. At land time it is refused while the predecessor is open, accepted only
//! when `main`'s tip is the predecessor's merge commit whose tree equals the predecessor head's tree,
//! and discarded on any other `main` movement.
use super::git;
use super::speculative_cli::{emit_land_telemetry, LandTelemetry};
use super::train::Predecessor;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Predecessor train metadata loaded from `.git/merge-batch/<name>.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PredecessorManifest {
    pub predecessor: Predecessor,
    pub branch: String,
    pub base: String,
    pub base_head: String,
    pub repo: Option<String>,
}

/// Pull request state of a predecessor train at land admission time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrState {
    Open,
    Closed,
    Merged,
}

impl PrState {
    /// Parses a case-insensitive PR state string (`open`, `closed`, or `merged`).
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "open" => Ok(Self::Open),
            "closed" => Ok(Self::Closed),
            "merged" => Ok(Self::Merged),
            other => Err(format!(
                "invalid --pr-state {other:?}: expected open, closed or merged"
            )),
        }
    }
}

/// Live GitHub status of the predecessor's batch PR.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PredecessorPrStatus {
    pub state: PrState,
    pub merge_commit: Option<String>,
}

/// Outcome of evaluating a speculative candidate for landing on `main`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum LandDecision {
    Refuse {
        code: &'static str,
        reason: String,
    },
    Accept {
        reason: String,
        merge_commit: String,
        tree: String,
    },
    Discard {
        code: &'static str,
        reason: String,
    },
}

#[derive(Deserialize)]
struct BatchManifestRow {
    name: Option<String>,
    repo: Option<String>,
    status: Option<String>,
    branch: Option<String>,
    base: Option<String>,
    head: Option<String>,
    pr: Option<u64>,
}

fn valid_sha(sha: &str) -> bool {
    sha.len() == 40
        && sha
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn valid_train_name(name: &str) -> Result<(), String> {
    let mut chars = name.chars();
    let ok = !name.is_empty()
        && name.len() <= 48
        && chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if ok {
        Ok(())
    } else {
        Err(format!(
            "invalid predecessor train name {name:?}: use letters, digits, '_' and '-'"
        ))
    }
}

fn common_dir(repo: &Path) -> Result<PathBuf, String> {
    let raw = git::out(
        repo,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    Ok(PathBuf::from(raw))
}

/// Reads `.git/merge-batch/<name>.json` and validates it as a pushed predecessor train.
pub fn load_predecessor(
    repo: &Path,
    name: &str,
    expected_repo: Option<&str>,
) -> Result<PredecessorManifest, String> {
    valid_train_name(name)?;
    let path = common_dir(repo)?
        .join("merge-batch")
        .join(format!("{name}.json"));
    let raw = std::fs::read(&path)
        .map_err(|e| format!("predecessor_missing: {} ({e})", path.display()))?;
    let row: BatchManifestRow = serde_json::from_slice(&raw)
        .map_err(|e| format!("predecessor_invalid: {}: {e}", path.display()))?;
    if let Some(found_name) = &row.name {
        if found_name != name {
            return Err(format!(
                "predecessor_mismatch: {} names {found_name:?}, expected {name:?}",
                path.display()
            ));
        }
    }
    if let (Some(exp), Some(got)) = (expected_repo, row.repo.as_deref()) {
        if !exp.eq_ignore_ascii_case(got) {
            return Err(format!(
                "predecessor_repo_mismatch: {name} belongs to {got}, expected {exp}"
            ));
        }
    }
    if let Some(status) = row.status.as_deref() {
        if status != "pushed" {
            return Err(format!(
                "predecessor_not_pushed: train {name} has status {status:?}, must be pushed before building on it"
            ));
        }
    }
    let head = row
        .head
        .filter(|h| valid_sha(h))
        .ok_or_else(|| format!("predecessor_not_pushed: train {name} has no pushed head sha"))?;
    let pr = row.pr.filter(|p| *p > 0).ok_or_else(|| {
        format!("predecessor_not_pushed: train {name} has no pull request number")
    })?;
    let branch = row
        .branch
        .filter(|b| !b.trim().is_empty())
        .ok_or_else(|| format!("predecessor_invalid: train {name} has no branch"))?;
    let base = row
        .base
        .filter(|b| !b.trim().is_empty())
        .unwrap_or_else(|| "main".into());
    Ok(PredecessorManifest {
        predecessor: Predecessor {
            name: name.to_owned(),
            head: head.clone(),
            pr,
        },
        branch,
        base,
        base_head: head,
        repo: row.repo,
    })
}

/// Evaluates whether a speculative candidate built on `pred` may land on `main_tip`.
///
/// Refuses while the predecessor PR is open (or waiting on its merge commit), accepts only when
/// `main_tip` is the predecessor's merge commit containing `pred.head` with equal tree (or when
/// `main_tip` equals `pred.head` after a fast-forward landing), and discards on any other `main`
/// movement or differing trees.
pub fn evaluate_speculative_land(
    repo: &Path,
    train_name: &str,
    candidate_head: Option<&str>,
    pred: &Predecessor,
    pr_status: &PredecessorPrStatus,
    main_tip: &str,
    telemetry_dir: Option<&Path>,
) -> Result<LandDecision, String> {
    if !valid_sha(main_tip) {
        return Err(format!(
            "invalid main_tip {main_tip:?}: expected 40-hex lowercase sha"
        ));
    }
    if !valid_sha(&pred.head) {
        return Err(format!(
            "invalid predecessor head {:?}: expected 40-hex lowercase sha",
            pred.head
        ));
    }
    git::out(
        repo,
        &["rev-parse", "--verify", &format!("{main_tip}^{{commit}}")],
    )?;
    git::out(
        repo,
        &[
            "rev-parse",
            "--verify",
            &format!("{}^{{commit}}", pred.head),
        ],
    )?;

    let mut main_tree: Option<String> = None;
    let mut pred_tree: Option<String> = None;
    let decision = match pr_status.state {
        PrState::Open => LandDecision::Refuse {
            code: "predecessor_open",
            reason: format!(
                "predecessor {} (PR #{}) is still open; land it before landing {}",
                pred.name, pred.pr, train_name
            ),
        },
        PrState::Closed => LandDecision::Discard {
            code: "predecessor_closed",
            reason: format!(
                "predecessor {} (PR #{}) closed without merging; discard {} and rebuild on main",
                pred.name, pred.pr, train_name
            ),
        },
        PrState::Merged => {
            // Fast-forward landings (tested-ff) can mark the PR merged without a mergeCommit while main is pred.head.
            let target = match pr_status.merge_commit.as_deref() {
                None if main_tip == pred.head => Some(pred.head.as_str()),
                None => None,
                Some(mc) if !valid_sha(mc) => {
                    return Err(format!(
                        "invalid merge_commit {mc:?}: expected 40-hex lowercase sha"
                    ))
                }
                Some(mc) => Some(mc),
            };
            match target {
                None => LandDecision::Refuse {
                    code: "predecessor_merge_pending",
                    reason: format!(
                        "predecessor {} (PR #{}) is merged but merge commit is not available yet",
                        pred.name, pred.pr
                    ),
                },
                Some(mc) if main_tip != mc => LandDecision::Discard {
                    code: "main_moved",
                    reason: format!(
                        "main's tip {main_tip} is not predecessor {} merge commit {mc}; discard {train_name} and rebuild on main",
                        pred.name
                    ),
                },
                Some(mc) => {
                    let mt = git::out(repo, &["rev-parse", &format!("{main_tip}^{{tree}}")])?;
                    let pt = git::out(repo, &["rev-parse", &format!("{}^{{tree}}", pred.head)])?;
                    main_tree = Some(mt.clone());
                    pred_tree = Some(pt.clone());
                    if mt != pt {
                        LandDecision::Discard {
                            code: "tree_mismatch",
                            reason: format!(
                                "main's tip {main_tip} tree {mt} differs from predecessor {} head {} tree {pt}; discard {train_name} and rebuild on main",
                                pred.name, pred.head
                            ),
                        }
                    } else if !git::is_ancestor(repo, &pred.head, main_tip)? {
                        LandDecision::Discard {
                            code: "predecessor_not_ancestor",
                            reason: format!(
                                "main's tip {main_tip} does not descend from predecessor {} head {}; discard {train_name} and rebuild on main",
                                pred.name, pred.head
                            ),
                        }
                    } else {
                        LandDecision::Accept {
                            reason: format!(
                                "predecessor {} merged at {mc} with matching tree {mt}",
                                pred.name
                            ),
                            merge_commit: mc.to_owned(),
                            tree: mt,
                        }
                    }
                }
            }
        }
    };

    emit_land_telemetry(
        telemetry_dir,
        &LandTelemetry {
            train_name,
            candidate_head,
            pred,
            pr_status,
            main_tip,
            main_tree: main_tree.as_deref(),
            pred_tree: pred_tree.as_deref(),
            decision: &decision,
        },
    )?;
    Ok(decision)
}
