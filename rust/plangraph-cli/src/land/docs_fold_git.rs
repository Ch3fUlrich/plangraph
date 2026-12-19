//! Prepare a single fold commit based on the verified landing, without updating main.
use std::path::Path;
use std::process::{Command, Output};

use super::docs_fold::{candidates, fold, AREAS};

fn command(root: &Path, args: &[&str]) -> Result<Output, String> {
    Command::new("git")
        .current_dir(root)
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .args(args)
        .output()
        .map_err(|e| format!("git {}: {e}", args[0]))
}

pub(super) fn read(root: &Path, args: &[&str]) -> Result<String, String> {
    let out = command(root, args)?;
    if !out.status.success() {
        return Err(format!(
            "git {}: {}",
            args[0],
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn revision(root: &Path, rev: &str) -> Result<String, String> {
    Ok(read(
        root,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{rev}^{{commit}}"),
        ],
    )?
    .trim()
    .to_owned())
}

fn landed_inputs(root: &Path, base: &str, merge: &str) -> Result<(String, String), String> {
    let base = revision(root, base)?;
    let merge = revision(root, merge)?;
    if !command(root, &["merge-base", "--is-ancestor", &base, &merge])?
        .status
        .success()
    {
        return Err(format!("fold-docs: {base} is not an ancestor of {merge}"));
    }
    Ok((base, merge))
}

pub(super) fn measure(root: &Path, range: &str) -> Result<Vec<String>, String> {
    let (base, head) = range
        .split_once("..")
        .filter(|(base, head)| !base.is_empty() && !head.is_empty() && !head.starts_with('.'))
        .ok_or("usage: fold-docs --measure BASE..HEAD")?;
    let base = revision(root, base)?;
    let head = revision(root, head)?;
    AREAS
        .iter()
        .map(|(_, reference)| {
            let count = read(
                root,
                &[
                    "log",
                    "--full-history",
                    "--no-merges",
                    "--format=%H",
                    &format!("{base}..{head}"),
                    "--",
                    reference,
                ],
            )?
            .lines()
            .count();
            Ok(format!("{reference}: {count} direct edit(s) in {range}"))
        })
        .collect()
}

pub(super) fn prepare(
    root: &Path,
    train: u64,
    base: &str,
    merge: &str,
) -> Result<Vec<String>, String> {
    let (base, merge) = landed_inputs(root, base, merge)?;
    let added = read(
        root,
        &[
            "diff",
            "--name-only",
            "--diff-filter=A",
            "--no-renames",
            "-z",
            &base,
            &merge,
            "--",
            "docs",
        ],
    )?;
    let paths = candidates(&added);
    let mut lines = vec![format!(
        "docs fold train #{train} base={base} merge={merge}"
    )];
    let mut metrics = measure(root, &format!("{base}..{merge}"))?;
    lines.extend(super::docs_audit::run(root, &base, &merge)?);
    if paths.is_empty() {
        lines.push("folded 0 fragment(s)".into());
        lines.append(&mut metrics);
        return Ok(lines);
    }

    let temp = pg_worker_core::work_disks::checkout_tempdir(
        root,
        pg_worker_core::work_disks::CheckoutKind::Trains,
        "train-docs-fold-",
    )
    .map_err(|e| e.to_string())?;
    let tree = temp.path();
    pg_worker_core::work_copies::attach(
        root,
        tree,
        &merge,
        pg_worker_core::work_copies::Owner {
            kind: pg_worker_core::work_disks::CheckoutKind::Trains,
            run_id: None,
            item_keys: &[],
        },
    )
    .map_err(|error| error.to_string())?;
    let result = prepare_commit(tree, train, &merge, &paths);
    let cleanup =
        pg_worker_core::work_copies::detach(root, tree).map_err(|error| error.to_string());
    if cleanup.is_err() {
        let _ = temp.keep();
    }
    lines.extend(result?);
    cleanup?;
    lines.append(&mut metrics);
    Ok(lines)
}

fn existing(root: &Path, branch: &str, merge: &str, tree: &str) -> Result<Option<String>, String> {
    let out = command(root, &["show-ref", "--verify", "--hash", branch])?;
    if !out.status.success() {
        // show-ref --verify --quiet has a distinct missing-ref status on supported Git versions.
        let absent = command(root, &["show-ref", "--verify", "--quiet", branch])?;
        if absent.status.code() == Some(1) {
            return Ok(None);
        }
        return Err(format!(
            "cannot read {branch}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let head = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let summary = read(root, &["show", "-s", "--format=%P%n%T", &head])?;
    if summary.trim() != format!("{merge}\n{tree}") {
        return Err(format!(
            "{branch} already exists with a different parent or tree"
        ));
    }
    Ok(Some(head))
}

fn prepare_commit(
    root: &Path,
    train: u64,
    merge: &str,
    paths: &[&str],
) -> Result<Vec<String>, String> {
    let report = fold(root, paths, true)?;
    let mut lines: Vec<_> = report
        .kept
        .into_iter()
        .map(|why| format!("kept {why}"))
        .collect();
    if report.folded == 0 {
        lines.push("folded 0 fragment(s)".into());
        return Ok(lines);
    }
    let mut stage = vec!["--literal-pathspecs", "add", "-A", "--"];
    stage.extend(report.paths.iter().map(String::as_str));
    read(root, &stage)?;
    let tree = read(root, &["write-tree"])?;
    let branch = format!("refs/heads/land/docs-fold-{train}");
    if let Some(head) = existing(root, &branch, merge, tree.trim())? {
        lines.push(format!("{branch} already prepared at {head}"));
        return Ok(lines);
    }
    let message = format!("Fold documentation fragments of train #{train}\n\nWriter: plangraph land-train fold-docs\nChangelog: skip (fold existing documentation)\n");
    read(
        root,
        &[
            "-c",
            "user.name=plangraph-land",
            "-c",
            "user.email=land@example.invalid",
            "commit",
            "-qm",
            &message,
        ],
    )?;
    let head = revision(root, "HEAD")?;
    let actual = read(root, &["show", "-s", "--format=%P%n%T", &head])?;
    if actual.trim() != format!("{merge}\n{}", tree.trim()) {
        return Err(format!(
            "fold-docs: commit {head} differs from the planned tree or parent"
        ));
    }
    let zero = "0".repeat(head.len());
    if let Err(error) = read(root, &["update-ref", &branch, &head, &zero]) {
        let winner = existing(root, &branch, merge, tree.trim())?.ok_or(error)?;
        lines.push(format!("{branch} already prepared at {winner}"));
        return Ok(lines);
    }
    lines.push(format!(
        "folded {} fragment(s) on {branch} at {head}",
        report.folded
    ));
    Ok(lines)
}
