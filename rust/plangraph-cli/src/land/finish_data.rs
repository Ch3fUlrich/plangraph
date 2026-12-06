//! The data PR of `land-train finish`: the GO row committed in a temporary worktree of the router
//! data repository and pushed on its own branch, then its pull request (an open one is reused)
//! merged once its checks are green. A PR that is not green stays open; the next run merges it.
use super::{gh, git, json, Finish, Host, BASE};
use crate::land::finish_row::{self as rows, CHANGELOG, DECISIONS_LOG};
use crate::wait::Outcome;
use std::path::Path;

/// The row and changelog line of decision `decision`, to land on `branch` of the data repository `slug`.
#[derive(Clone, Copy)]
pub(super) struct DataRow<'a> {
    pub slug: &'a str,
    pub branch: &'a str,
    pub decision: u64,
    pub table_row: &'a str,
    pub line: &'a str,
}

/// Commit the row on its branch in a temporary worktree (removed with the local branch in every
/// case), push it, then merge its PR.
pub(super) fn land_row(f: &Finish, host: &mut dyn Host, row: &DataRow) -> Result<u64, String> {
    let scratch = tempfile::tempdir().map_err(|e| e.to_string())?;
    let tree = scratch.path().join("data");
    let tree_arg = tree.to_string_lossy().into_owned();
    host.run(git(
        &f.data_repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            row.branch,
            &tree_arg,
            &format!("origin/{BASE}"),
        ],
    ))?;
    let pushed = commit_and_push(f, host, &tree, row);
    let removed = host.run(git(
        &f.data_repo,
        &["worktree", "remove", "--force", &tree_arg],
    ));
    let deleted = host.run(git(&f.data_repo, &["branch", "-D", row.branch]));
    let head = pushed?;
    removed?;
    deleted?;
    merge_pr(f, host, row.slug, row.branch, row.decision, &head)
}

fn commit_and_push(
    f: &Finish,
    host: &mut dyn Host,
    tree: &Path,
    row: &DataRow,
) -> Result<String, String> {
    let edit = |path: &str, change: &dyn Fn(&str) -> Result<String, String>| {
        let file = tree.join(path);
        let text = std::fs::read_to_string(&file).map_err(|e| format!("{path}: {e}"))?;
        std::fs::write(&file, change(&text)?).map_err(|e| format!("{path}: {e}"))
    };
    edit(DECISIONS_LOG, &|text: &str| {
        rows::insert_row(text, row.table_row)
    })?;
    edit(CHANGELOG, &|text: &str| {
        rows::insert_changelog(text, row.line)
    })?;
    host.run(git(tree, &["add", DECISIONS_LOG, CHANGELOG]))?;
    host.run(git(tree, &["commit", "-q", "-m", &title(f, row.decision)]))?;
    let head = host
        .run(git(tree, &["rev-parse", "HEAD"]))?
        .trim()
        .to_owned();
    let branch = row.branch;
    host.run(git(
        tree,
        &[
            "push",
            "-q",
            "origin",
            &format!("{branch}:refs/heads/{branch}"),
        ],
    ))?;
    Ok(head)
}

fn title(f: &Finish, decision: u64) -> String {
    format!("D-{decision}: GO row for PR #{}", f.pr)
}

/// The open PR of `branch` in `slug`, if any.
fn open_pr(host: &mut dyn Host, slug: &str, branch: &str) -> Result<Option<u64>, String> {
    let owner = slug.split('/').next().unwrap_or_default();
    let found = host.run(gh(&[
        "api",
        &format!("repos/{slug}/pulls?state=open&head={owner}:{branch}"),
    ]))?;
    Ok(json(&found, "open data PRs")?
        .as_array()
        .and_then(|prs| prs.first())
        .and_then(|pr| pr["number"].as_u64()))
}

/// Close the open PR of `branch`, if any (a row branch whose D-id another row took).
pub(super) fn close_open_pr(
    host: &mut dyn Host,
    slug: &str,
    branch: &str,
) -> Result<Option<u64>, String> {
    let Some(pr) = open_pr(host, slug, branch)? else {
        return Ok(None);
    };
    host.run(gh(&[
        "api",
        "-X",
        "PATCH",
        &format!("repos/{slug}/pulls/{pr}"),
        "-f",
        "state=closed",
    ]))?;
    Ok(Some(pr))
}

/// Open the PR of `branch` (or take its open one), wait for its checks and merge it at `head`.
pub(super) fn merge_pr(
    f: &Finish,
    host: &mut dyn Host,
    slug: &str,
    branch: &str,
    decision: u64,
    head: &str,
) -> Result<u64, String> {
    let pulls = format!("repos/{slug}/pulls");
    let pr = match open_pr(host, slug, branch)? {
        Some(pr) => pr,
        None => {
            let body = format!(
                "GO row for PR #{}, written by plangraph land-train finish; go-row check accept.",
                f.pr
            );
            let opened = host.run(gh(&[
                "api",
                "-X",
                "POST",
                &pulls,
                "-f",
                &format!("title={}", title(f, decision)),
                "-f",
                &format!("head={branch}"),
                "-f",
                &format!("base={BASE}"),
                "-f",
                &format!("body={body}"),
            ]))?;
            json(&opened, "data PR")?["number"]
                .as_u64()
                .ok_or("data PR: no number")?
        }
    };
    match host.wait_pr(slug, pr, &f.data_workflow, f.data_deadline) {
        Outcome::Green { .. } => {}
        other => {
            return Err(format!(
                "data PR #{pr} checks {}: {}; left open, the next run merges it",
                other.word(),
                other.detail()
            ))
        }
    }
    let merged = host.run(gh(&[
        "api",
        "-X",
        "PUT",
        &format!("{pulls}/{pr}/merge"),
        "-f",
        "merge_method=merge",
        "-f",
        &format!("sha={head}"),
    ]))?;
    if json(&merged, "data PR merge")?["merged"] != true {
        return Err(format!("data PR #{pr} was not merged: {}", merged.trim()));
    }
    Ok(pr)
}
