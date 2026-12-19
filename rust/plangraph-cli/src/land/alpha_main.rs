//! Isolate the only conflict the main catch-up can resolve automatically.
use super::git;
use std::{collections::BTreeSet, path::Path};

/// Prove that main's entire change to each conflicted path is already present in alpha's history.
pub(super) fn equivalent(
    repo: &Path,
    alpha: &str,
    main: &str,
    conflicts: &[String],
) -> Result<bool, String> {
    let cherry = git::out(repo, &["cherry", alpha, main])?;
    let patches: BTreeSet<_> = cherry
        .lines()
        .filter_map(|line| line.strip_prefix("- "))
        .collect();
    if patches.is_empty() || conflicts.is_empty() {
        return Ok(false);
    }
    let fork = git::out(repo, &["merge-base", "--all", alpha, main])?;
    if fork.contains('\n') {
        return Ok(false);
    }
    let main_commits = git::out(
        repo,
        &[
            "rev-list",
            "--first-parent",
            "--reverse",
            "--parents",
            &format!("{fork}..{main}"),
        ],
    )?;
    for path in conflicts {
        if path_delta(repo, &fork, main, path)?.is_empty() {
            return Ok(false);
        }
        let mut from = fork.as_str();
        for line in main_commits.lines() {
            let mut fields = line.split_ascii_whitespace();
            let (Some(commit), Some(parent)) = (fields.next(), fields.next()) else {
                return Ok(false);
            };
            if parent != from
                || (!path_delta(repo, parent, commit, path)?.is_empty()
                    && !patches.contains(commit))
            {
                return Ok(false);
            }
            from = commit;
        }
        if from != main {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Compare blob IDs and modes for a literal path, including deletions and type changes.
fn path_delta(repo: &Path, from: &str, to: &str, path: &str) -> Result<Vec<u8>, String> {
    git::bytes(
        repo,
        &[
            "--literal-pathspecs",
            "diff",
            "--raw",
            "--no-renames",
            "--no-abbrev",
            "-z",
            from,
            to,
            "--",
            path,
        ],
    )
}

/// Retain alpha's side of each conflict made redundant by the patch already in its history.
pub(super) fn retain_alpha(repo: &Path, conflicts: &[String]) -> Result<(), String> {
    for path in conflicts {
        let ours = format!(":2:{path}");
        if git::out(repo, &["rev-parse", "--verify", &ours]).is_ok() {
            git::out(
                repo,
                &["--literal-pathspecs", "checkout", "--ours", "--", path],
            )?;
            git::out(repo, &["--literal-pathspecs", "add", "--", path])?;
        } else {
            git::out(repo, &["--literal-pathspecs", "rm", "--", path])?;
        }
    }
    Ok(())
}
