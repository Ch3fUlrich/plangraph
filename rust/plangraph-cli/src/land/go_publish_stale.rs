//! Supersede open computed GO attempts once a fresh snapshot is pinned.
use super::*;
use std::collections::BTreeSet;

/// Close old row PRs only when their committed decision names this train and repository.
pub(super) fn close(
    f: &Finish,
    host: &mut dyn Host,
    slug: &str,
    current: &str,
    tip: &str,
    evidence: &Evidence,
) -> Result<(), String> {
    let pr = evidence.pr;
    let git_repo = &f.data_repo;
    let listing = git::out(
        git_repo,
        &[
            "ls-remote",
            "--heads",
            "origin",
            &format!("refs/heads/land/computed-d*-go-{pr}"),
            &format!("refs/heads/land/computed-d*-go-{pr}-*"),
        ],
    )?;
    for line in listing.lines() {
        let Some((head, reference)) = line.split_once('\t') else {
            continue;
        };
        let Some(branch) = reference.strip_prefix("refs/heads/") else {
            continue;
        };
        if branch == current || !chain::full_sha(head) {
            continue;
        }
        let Some(id) = branch
            .strip_prefix("land/computed-d")
            .and_then(|value| value.split_once("-go-"))
            .map(|(id, _)| id)
            .and_then(|id| id.parse::<u64>().ok())
        else {
            continue;
        };
        git::out(git_repo, &["fetch", "--quiet", "origin", head])?;
        let Some(parent) = row_fork(git_repo, tip, head)?.filter(|parent| parent != tip) else {
            continue;
        };
        let before = git::out(git_repo, &["show", &format!("{parent}:{DECISIONS_LOG}")])?;
        let after = git::out(git_repo, &["show", &format!("{head}:{DECISIONS_LOG}")])?;
        if owns_row(&before, &after, id, evidence) {
            finish::data::close_open_pr(host, slug, branch)?;
        }
    }
    Ok(())
}

/// Find the base of a single row commit followed only by merges from protected decisions history.
pub(super) fn row_fork(repo: &Path, tip: &str, head: &str) -> Result<Option<String>, String> {
    let history = git::out(repo, &["rev-list", "--parents", &format!("{tip}..{head}")])?;
    let outside: BTreeSet<_> = history
        .lines()
        .filter_map(|line| line.split_ascii_whitespace().next())
        .collect();
    let mut fork = None;
    for line in history.lines() {
        let mut parents = line.split_ascii_whitespace().skip(1);
        match (parents.next(), parents.next(), parents.next()) {
            (Some(base), None, None) if !outside.contains(base) && fork.is_none() => {
                fork = Some(base);
            }
            (Some(left), Some(right), None)
                if outside.contains(left) != outside.contains(right) => {}
            _ => return Ok(None),
        };
    }
    Ok(fork.map(str::to_owned))
}

/// Recognize a new decision from this repository and pull request on the stale branch.
fn owns_row(before: &str, after: &str, id: u64, evidence: &Evidence) -> bool {
    let pr = evidence.pr;
    let prefix = format!("| D-{id} |");
    !before.lines().any(|line| line.starts_with(&prefix))
        && after
            .lines()
            .filter(|line| line.starts_with(&prefix))
            .any(|row| {
                row.split('|')
                    .nth(3)
                    .map(str::trim)
                    .and_then(go_statement::statement)
                    .filter(|statement| {
                        computed(statement, &evidence.repo).is_ok_and(|binding| binding.is_some())
                    })
                    .and_then(|statement| go_statement::binding(statement, &evidence.repo))
                    .is_some_and(|(row_pr, _)| row_pr == pr)
            })
}

#[cfg(test)]
#[test]
fn a_stale_branch_must_have_introduced_this_trains_go() {
    let mut e = crate::land::go_verify_tests::green();
    e.manifest = "a".repeat(64);
    let row = rows::table_row(42, "fixture", &cell(&e, &["fixture:READY".into()]));
    assert!(owns_row("", &row, 42, &e));
    assert!(!owns_row(&row, &row, 42, &e));
    let mut foreign = e;
    foreign.repo = "elsewhere/repository".into();
    assert!(!owns_row("", &row, 42, &foreign));
}
