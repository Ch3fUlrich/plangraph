//! Prepare the train merge's second parent from an accepted batch's own commits.
use super::{cut, git};
use std::collections::BTreeMap;
use std::path::Path;

/// A linear batch range must begin at its pinned writer base.
pub(super) fn source_commits(repo: &Path, base: &str, head: &str) -> Result<Vec<String>, String> {
    if !super::chain::full_sha(base)
        || !super::chain::full_sha(head)
        || !git::is_ancestor(repo, base, head)?
    {
        return Err(format!("invalid writer range {base}..{head}"));
    }
    let range = format!("{base}..{head}");
    if !git::out(repo, &["rev-list", "--merges", &range])?.is_empty() {
        return Err(format!("writer range {range} contains a merge"));
    }
    let commits = git::commits(repo, &range)?;
    if commits.is_empty() {
        return Err(format!("writer range {range} has no commits"));
    }
    Ok(commits)
}

/// Find pinned writer bases from exact accepted native run receipts for this checkout.
pub(super) fn native_bases(home: &Path, repo: &Path) -> Result<BTreeMap<String, String>, String> {
    let root = home.join(".local/state/plangraph/runs");
    let repo = repo.canonicalize().map_err(|error| error.to_string())?;
    let mut bases = BTreeMap::new();
    let rows = match std::fs::read_dir(root) {
        Ok(rows) => rows,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(bases),
        Err(error) => return Err(error.to_string()),
    };
    for row in rows {
        let path = row
            .map_err(|error| error.to_string())?
            .path()
            .join("record.json");
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.to_string()),
        };
        let record: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
        if record["run_kind"] != "native-codex" {
            continue;
        }
        let scope = record["repo"]
            .as_str()
            .and_then(|path| Path::new(path).canonicalize().ok());
        if scope.as_ref() != Some(&repo) {
            continue;
        }
        let Some(base) = record["admitted_base_sha"]
            .as_str()
            .filter(|sha| super::chain::full_sha(sha))
        else {
            continue;
        };
        for review in record["reviews"].as_array().into_iter().flatten() {
            let Some(head) = review["head_acceptance"]["head"]
                .as_str()
                .filter(|sha| super::chain::full_sha(sha))
            else {
                continue;
            };
            if review["verdict"] != "ACCEPT" || review["head"] != head {
                continue;
            }
            if let Some(previous) = bases.insert(head.to_owned(), base.to_owned()) {
                if previous != base {
                    return Err(format!(
                        "conflicting writer ranges for accepted head {head}"
                    ));
                }
            }
        }
    }
    Ok(bases)
}

/// Replay onto the current prefix, then restore the scratch checkout to that prefix.
/// Returning no merge parent means that the accepted batch cannot yet apply.
pub(super) fn prepare(
    checkout: &Path,
    prefix: &str,
    commits: &[String],
    date: &str,
) -> Result<Option<String>, String> {
    let replayed = commits
        .iter()
        .try_for_each(|commit| cut::pick_at(checkout, commit, Some(date)));
    let parent = match replayed {
        Ok(()) => Some(git::out(checkout, &["rev-parse", "HEAD"])?),
        Err(error) => {
            if git::out(checkout, &["rev-parse", "--verify", "CHERRY_PICK_HEAD"]).is_err() {
                return Err(error);
            }
            git::out(checkout, &["cherry-pick", "--abort"])?;
            None
        }
    };
    git::out(checkout, &["checkout", "-q", "--detach", prefix])?;
    Ok(parent)
}
