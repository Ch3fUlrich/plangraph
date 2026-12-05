//! Where the decisions ledger lives: one in-repo directory, read and written by every tool.
//!
//! The rules in force, the append-only decisions log, the router changelog and the operator
//! questions and answers are tracked under `decisions/` of this repository. Tools that read
//! a committed copy (`git show origin/main:<path>`) use the repo-relative constants; tools that
//! read or write the working tree use [`dir`], which honours `PLANGRAPH_DECISIONS_DIR` so a test
//! or a second checkout can point at another copy.
use std::path::{Path, PathBuf};

/// Repo-relative directory of the ledger.
pub const DIR: &str = "decisions";
/// Rules in force.
pub const RULES: &str = "decisions/DECISIONS.md";
/// Append-only decisions log, newest row first; GO rows land here.
pub const LOG: &str = "decisions/decisions-log.md";
/// Router changelog, one line per landed or decided item.
pub const CHANGELOG: &str = "decisions/CHANGELOG.md";
/// Measured lessons with their D-id or incident.
pub const LESSONS: &str = "decisions/LESSONS.md";
/// Open operator questions.
pub const QUESTIONS: &str = "decisions/QUESTIONS.md";
/// Answered questions, never deleted.
pub const ANSWERS: &str = "decisions/ANSWERS.md";
/// The ledger files moved from the router data repository.
pub const LEDGER: [&str; 6] = [RULES, LOG, CHANGELOG, LESSONS, QUESTIONS, ANSWERS];
/// `id<TAB>source` index of decision ids; absent until a tool generates it.
pub const INDEX: &str = "decisions/decisions-index.tsv";
/// Overrides the working-tree ledger directory.
pub const DIR_ENV: &str = "PLANGRAPH_DECISIONS_DIR";

/// The ledger directory for a checkout rooted at `repo_root`: `PLANGRAPH_DECISIONS_DIR` when set
/// and non-empty, else `<repo_root>/decisions`.
pub fn dir(repo_root: &Path) -> PathBuf {
    match std::env::var_os(DIR_ENV) {
        Some(value) if !value.is_empty() => PathBuf::from(value),
        _ => repo_root.join(DIR),
    }
}

/// The working-tree path of a ledger file named by one of the repo-relative constants.
pub fn file(repo_root: &Path, repo_relative: &str) -> PathBuf {
    let name = repo_relative
        .strip_prefix(DIR)
        .map(|rest| rest.trim_start_matches('/'))
        .unwrap_or(repo_relative);
    dir(repo_root).join(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constants_share_the_directory() {
        for path in LEDGER.iter().chain([&INDEX]) {
            assert!(path.starts_with("decisions/"), "{path}");
        }
    }

    #[test]
    fn file_maps_a_constant_under_the_root() {
        // DIR_ENV is process-global; this test only checks the default when it is unset.
        if std::env::var_os(DIR_ENV).is_none() {
            assert_eq!(
                file(Path::new("/r"), LOG),
                Path::new("/r/decisions/decisions-log.md")
            );
        }
    }
}
