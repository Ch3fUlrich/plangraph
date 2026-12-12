//! A disposable detached checkout of one exact commit, shared by the fast checks and the
//! spawner's check role so both test the named head and never the caller's working tree.

use super::{fast_check_state_dir, mutation_lock};
use crate::git::{check_rev, git, GitError};
use std::path::{Path, PathBuf};
use tempfile::TempDir;

const SLOT_OWNER: &str = "plangraph-fast-check-slot";

/// Resolve the canonical Git administration directory that identifies one worktree.
pub fn git_dir(path: &Path) -> Result<PathBuf, GitError> {
    Ok(PathBuf::from(git(path, &["rev-parse", "--absolute-git-dir"])?).canonicalize()?)
}

/// Refuse to repurpose a checkout unless fast checks created it for this slot.
fn require_slot_owner(repo: &Path, src: &Path) -> Result<PathBuf, GitError> {
    let refuse =
        || std::io::Error::other("FC-REFUSED: slot checkout has a different worktree identity");
    if src.symlink_metadata()?.is_symlink() || src.canonicalize()? == repo.canonicalize()? {
        return Err(refuse().into());
    }
    let dir = git_dir(src)?;
    let common = |path: &Path| -> Result<PathBuf, GitError> {
        Ok(PathBuf::from(git(
            path,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )?)
        .canonicalize()?)
    };
    let registration = std::fs::read_to_string(dir.join("gitdir")).map_err(|_| refuse())?;
    let expected = src.join(".git").canonicalize()?;
    if common(src)? != common(repo)?
        || dir == git_dir(repo)?
        || Path::new(registration.trim()).canonicalize()? != expected
        || !git(src, &["branch", "--show-current"])?.is_empty()
    {
        return Err(refuse().into());
    }
    if !dir.join(SLOT_OWNER).is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "FC-REFUSED: slot checkout has a different worktree identity",
        )
        .into());
    }
    Ok(dir)
}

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
            crate::cleanup_policy::remove(
                self.directory.path(),
                Some(&self.repo),
                None,
                "detached-fast-check-worktree",
                || {
                    git(
                        &self.repo,
                        &["worktree", "remove", "--force", "--", &checkout],
                    )
                    .map_err(std::io::Error::other)
                },
            )
            .map_err(GitError::from)
        })();
        if removed.is_err() {
            let _ = self.directory.keep();
        }
        removed.map(|_| ())
    }
}

/// Bring the persistent checkout `src` of `repo` to `head`, in place.
///
/// Only files that differ between the old and new head change, so the unchanged ones keep their
/// mtime and cargo, which compares mtimes with its fingerprints, rebuilds only the changed crates
/// and their dependents. A missing `src` is created again. The caller must hold the
/// cargo slot the checkout belongs to: nothing else may use `src` meanwhile.
pub fn refresh_persistent(repo: &Path, src: &Path, head: &str) -> Result<(), GitError> {
    check_rev(head)?;
    let _lock = mutation_lock(repo)?;
    crate::cleanup_policy::Policy::load()?.check(src, Some(repo))?;
    let target = src.to_string_lossy().into_owned();
    if src.symlink_metadata().is_ok() {
        require_slot_owner(repo, src)?;
        git(src, &["checkout", "-q", "--detach", "-f", head])?;
        git(src, &["clean", "-fdq"])?;
        return Ok(());
    }
    // The checkout may have disappeared while its Git registration survived.
    let _ = git(repo, &["worktree", "prune"]);
    if let Some(parent) = src.parent() {
        std::fs::create_dir_all(parent)?;
    }
    git(
        repo,
        &["worktree", "add", "--detach", "-f", "--", &target, head],
    )?;
    std::fs::write(git_dir(src)?.join(SLOT_OWNER), [])?;
    Ok(())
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
    #[test]
    fn a_persistent_checkout_moves_in_place_and_keeps_unchanged_files_untouched() {
        let (dir, _init) = repo();
        write(dir.path(), "keep.rs", "unchanged\n");
        let first = commit_all(dir.path(), "keep");
        write(dir.path(), "README.md", "second\n");
        let second = commit_all(dir.path(), "second");
        let holder = tempfile::tempdir().unwrap();
        let src = holder.path().join("slot-1.src");
        refresh_persistent(dir.path(), &src, &first).unwrap();
        let stamp = |name: &str| {
            std::fs::metadata(src.join(name))
                .unwrap()
                .modified()
                .unwrap()
        };
        let kept = stamp("keep.rs");
        std::thread::sleep(std::time::Duration::from_millis(30));
        refresh_persistent(dir.path(), &src, &second).unwrap();
        assert_eq!(git(&src, &["rev-parse", "HEAD"]).unwrap(), second);
        assert_eq!(
            std::fs::read_to_string(src.join("README.md")).unwrap(),
            "second\n"
        );
        assert_eq!(stamp("keep.rs"), kept, "an unchanged file kept its mtime");
        write(&src, "stray.txt", "left by a run\n");
        refresh_persistent(dir.path(), &src, &first).unwrap();
        assert!(
            !src.join("stray.txt").exists(),
            "untracked leftovers are cleaned"
        );
        std::fs::remove_dir_all(&src).unwrap();
        refresh_persistent(dir.path(), &src, &second).unwrap();
        assert_eq!(
            git(&src, &["rev-parse", "HEAD"]).unwrap(),
            second,
            "a missing checkout is added again"
        );
    }
}
