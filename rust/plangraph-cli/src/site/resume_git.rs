//! The Git check of `plangraph resume-digest --role`: per tree branch, ahead/behind the
//! base, dirty count and the commits since a stamp. Local git only, no optional locks.
use super::resume::cut;
use chrono::{DateTime, Utc};
use std::path::Path;
use std::process::Command;

const COMMITS_PER_TREE: usize = 5;

fn git(tree: &Path, args: &[&str]) -> Option<String> {
    let mut c = Command::new("git");
    c.arg("--no-optional-locks").arg("-C").arg(tree).args(args);
    pg_worker_core::host_command::isolate_git(&mut c);
    let out = c.output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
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
