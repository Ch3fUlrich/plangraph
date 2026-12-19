//! The Git check of `plangraph resume-digest --role`: per tree branch, ahead/behind the
//! base, dirty count and the commits since a stamp. Local git only, no optional locks.
use super::resume::cut;
use chrono::{DateTime, Utc};
use std::path::Path;
use std::process::{Command, Output};

const COMMITS_PER_TREE: usize = 5;

/// Read local Git state with the caller's repository overrides removed.
fn git_output(tree: &Path, args: &[&str]) -> std::io::Result<Output> {
    let mut c = Command::new("git");
    c.arg("--no-optional-locks").arg("-C").arg(tree).args(args);
    pg_worker_core::host_command::isolate_git(&mut c);
    c.output()
}

fn git(tree: &Path, args: &[&str]) -> Option<String> {
    let out = git_output(tree, args).ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Count lines in committed Python files, including a final line without a newline.
fn python_lines(tree: &Path, revision: &str) -> Option<u64> {
    let args = [
        "grep", "-G", "-I", "-c", "-z", "-e", "^", revision, "--", "*.py",
    ];
    let out = git_output(tree, &args).ok()?;
    if out.status.code() == Some(1) && out.stderr.is_empty() {
        return Some(0);
    }
    if !out.status.success() {
        return None;
    }
    let mut remaining = std::str::from_utf8(&out.stdout).ok()?;
    let mut total = 0_u64;
    while !remaining.is_empty() {
        let (_, after_path) = remaining.split_once('\0')?;
        let (count, rest) = after_path.split_once('\n')?;
        total = total.checked_add(count.parse::<u64>().ok()?)?;
        remaining = rest;
    }
    Some(total)
}

/// Show the previous UTC day's closing count and today's count at the committed tip.
pub(super) fn python_days(tree: &Path, now: DateTime<Utc>) -> Vec<String> {
    let Some(head) = git(tree, &["rev-parse", "--verify", "HEAD"]) else {
        return Vec::new();
    };
    let head = head.trim();
    let today = now.date_naive();
    let yesterday = today - chrono::Days::new(1);
    let before = format!("--before={yesterday}T23:59:59Z");
    let previous = git(tree, &["rev-list", "--first-parent", "-1", &before, head]);
    let previous = previous
        .as_deref()
        .map(str::trim)
        .filter(|sha| !sha.is_empty());
    let current_count = python_lines(tree, head);
    let row = |day, revision: &str, count: Option<u64>| {
        let count = count.map_or_else(|| "unavailable".into(), |count| count.to_string());
        format!("  PYTHON {day} head={revision} lines={count}")
    };
    let mut rows = Vec::new();
    if let Some(revision) = previous {
        let count = if revision == head {
            current_count
        } else {
            python_lines(tree, revision)
        };
        rows.push(row(yesterday, revision, count));
    }
    rows.push(row(today, head, current_count));
    rows
}

/// One tree: `  TREE: BRANCH | ahead A behind B | dirty N`, then its recent commits.
pub fn tree_summary(tree: &Path, base: &str, since: Option<DateTime<Utc>>) -> Vec<String> {
    let branch = git(tree, &["symbolic-ref", "-q", "--short", "HEAD"])
        .map(|b| b.trim().to_owned())
        .or_else(|| {
            git(tree, &["rev-parse", "--short", "HEAD"]).map(|h| format!("detached@{}", h.trim()))
        })
        .unwrap_or_else(|| "no commits".into());
    let sync = git(
        tree,
        &[
            "rev-list",
            "--left-right",
            "--count",
            &format!("HEAD...{base}"),
        ],
    )
    .and_then(|ab| {
        let (a, b) = ab.trim().split_once('\t')?;
        Some(format!("ahead {a} behind {b}"))
    })
    .unwrap_or_else(|| format!("no {base}"));
    let dirty = git(tree, &["status", "--porcelain"]).map_or("?".into(), |st| {
        st.lines()
            .filter(|l| !l.trim().is_empty())
            .count()
            .to_string()
    });
    let mut out = vec![cut(&format!(
        "  {}: {branch} | {sync} | dirty {dirty}",
        tree.display()
    ))];
    let limit = (COMMITS_PER_TREE + 1).to_string();
    let log = match since {
        Some(t) => {
            let since = format!("--since={}", t.format("%Y-%m-%dT%H:%M:%S+00:00"));
            git(tree, &["log", &since, "--format=%h %s", "-n", &limit])
        }
        None => git(tree, &["log", "--format=%h %s", "-n", "3"]),
    };
    let mut rows: Vec<String> = log.unwrap_or_default().lines().map(str::to_owned).collect();
    if rows.len() > COMMITS_PER_TREE {
        rows.truncate(COMMITS_PER_TREE);
        rows.push("+more commits".into());
    }
    if rows.is_empty() {
        if let Some(t) = since {
            rows.push(format!("no commits since {}", t.format("%H:%MZ")));
        }
    }
    out.extend(rows.iter().map(|r| cut(&format!("    {r}"))));
    out
}
