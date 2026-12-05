//! A disposable detached checkout of one exact commit, shared by the fast checks and the
//! spawner's check role so both test the named head and never the caller's working tree.

use super::{fast_check_state_dir, mutation_lock};
use crate::git::{check_rev, git, GitError};
use std::path::{Path, PathBuf};
use tempfile::TempDir;

/// A detached checkout of `head` under the shared fast-check state directory.
///
/// Drop does not unregister it: call [`Detached::remove`], which keeps the directory
/// on disk when Git cannot remove it, so disk hygiene still finds the registration.
pub struct Detached {
    repo: PathBuf,
    directory: TempDir,
}

impl Detached {
    /// Add a checkout of `head` (a commit present in `repo`) under the worktree lock.
    /// `label` names the producer in the directory name (`check-<random>-<label>`).
    pub fn add(repo: &Path, head: &str, label: &str) -> Result<Self, GitError> {
        check_rev(head)?;
        let state = fast_check_state_dir(repo)?;
        std::fs::create_dir_all(&state)?;
        let directory = tempfile::Builder::new()
            .prefix("check-")
            .suffix(&format!("-{label}"))
            .tempdir_in(&state)?;
        let checkout = directory.path().to_string_lossy().into_owned();
        let _lock = mutation_lock(repo)?;
        git(
            repo,
            &["worktree", "add", "--detach", "--", &checkout, head],
        )?;
        Ok(Detached {
            repo: repo.to_path_buf(),
            directory,
        })
    }

    pub fn path(&self) -> &Path {
        self.directory.path()
    }

    /// Unregister and delete the checkout (forced: it holds only build and test output).
    pub fn remove(self) -> Result<(), GitError> {
        let checkout = self.directory.path().to_string_lossy().into_owned();
        let removed = (|| {
            let _lock = mutation_lock(&self.repo)?;
            git(
                &self.repo,
                &["worktree", "remove", "--force", "--", &checkout],
            )
        })();
        if removed.is_err() {
            let _ = self.directory.keep();
        }
        removed.map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{commit_all, repo, write};

    #[test]
    fn a_detached_checkout_holds_the_named_commit_and_removal_unregisters_it() {
        let (dir, first) = repo();
        write(dir.path(), "README.md", "second\n");
        let second = commit_all(dir.path(), "second");
        let checkout = Detached::add(dir.path(), &first, "test").unwrap();
        let path = checkout.path().to_path_buf();
        assert_eq!(git(&path, &["rev-parse", "HEAD"]).unwrap(), first);
        assert_eq!(
            std::fs::read_to_string(path.join("README.md")).unwrap(),
            "hello\n"
        );
        assert_eq!(git(dir.path(), &["rev-parse", "HEAD"]).unwrap(), second);
        checkout.remove().unwrap();
        assert!(!path.exists());
        let listed = git(dir.path(), &["worktree", "list", "--porcelain"]).unwrap();
        assert_eq!(listed.matches("worktree ").count(), 1, "{listed}");
    }
}
