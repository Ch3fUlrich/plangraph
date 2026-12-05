//! The data PR of `land-train finish`: the GO row committed in a temporary worktree of the router
//! data repository, opened as a pull request, merged once its checks are green.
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

/// Commit the row on `branch` in a temporary worktree of the data repository, open its PR, wait
/// for its checks and merge it. The worktree and the local branch are removed in every case.
pub(super) fn land_row(f: &Finish, host: &mut dyn Host, row: &DataRow) -> Result<u64, String> {
    let branch = row.branch;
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
            branch,
            &tree_arg,
            &format!("origin/{BASE}"),
        ],
    ))?;
    let landed = commit_and_merge(f, host, &tree, row);
    let removed = host.run(git(
        &f.data_repo,
        &["worktree", "remove", "--force", &tree_arg],
    ));
    let deleted = host.run(git(&f.data_repo, &["branch", "-D", branch]));
    let pr = landed?;
    removed?;
    deleted?;
    Ok(pr)
}

fn commit_and_merge(
    f: &Finish,
    host: &mut dyn Host,
    tree: &Path,
    row: &DataRow,
) -> Result<u64, String> {
    let DataRow {
        slug: data_slug,
        branch,
        decision,
        table_row,
        line,
    } = *row;
    let edit = |path: &str, change: &dyn Fn(&str) -> Result<String, String>| {
        let file = tree.join(path);
        let text = std::fs::read_to_string(&file).map_err(|e| format!("{path}: {e}"))?;
        std::fs::write(&file, change(&text)?).map_err(|e| format!("{path}: {e}"))
    };
    edit(DECISIONS_LOG, &|text: &str| {
        rows::insert_row(text, table_row)
    })?;
    edit(CHANGELOG, &|text: &str| rows::insert_changelog(text, line))?;
    let title = format!("D-{decision}: GO row for PR #{}", f.pr);
    host.run(git(tree, &["add", DECISIONS_LOG, CHANGELOG]))?;
    host.run(git(tree, &["commit", "-q", "-m", &title]))?;
    let head = host
        .run(git(tree, &["rev-parse", "HEAD"]))?
        .trim()
        .to_owned();
    host.run(git(
        tree,
        &[
            "push",
            "-q",
            "origin",
            &format!("{branch}:refs/heads/{branch}"),
        ],
    ))?;
    let body = format!(
        "GO row for PR #{}, written by plangraph land-train finish; go-row check accept.",
        f.pr
    );
    let pulls = format!("repos/{data_slug}/pulls");
    let opened = host.run(gh(&[
        "api",
        "-X",
        "POST",
        &pulls,
        "-f",
        &format!("title={title}"),
        "-f",
        &format!("head={branch}"),
        "-f",
        &format!("base={BASE}"),
        "-f",
        &format!("body={body}"),
    ]))?;
    let pr = json(&opened, "data PR")?["number"]
        .as_u64()
        .ok_or("data PR: no number")?;
    match host.wait_pr(data_slug, pr, &f.data_workflow, f.data_deadline) {
        Outcome::Green { .. } => {}
        other => {
            return Err(format!(
                "data PR #{pr} checks {}: {}; left open, not merged",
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
