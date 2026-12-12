//! Preserve both versions of tracked edits before a host checkout is repaired.
use crate::drift::{bounded, git_with_hooks, text};
use std::{
    ffi::OsString,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

/// Invoke Git with normal hooks, optionally against a disposable index.
fn git(repo: &Path, args: &[&str], index: Option<&Path>) -> Result<String, String> {
    let mut command = git_with_hooks(repo, args);
    if args.starts_with(&["stash", "create"]) {
        // A checkout recovery snapshot does not depend on the user's commit identity.
        command.envs([
            ("GIT_AUTHOR_NAME", "Plangraph checkout recovery"),
            ("GIT_AUTHOR_EMAIL", "recovery@example.invalid"),
            ("GIT_COMMITTER_NAME", "Plangraph checkout recovery"),
            ("GIT_COMMITTER_EMAIL", "recovery@example.invalid"),
        ]);
    }
    if let Some(index) = index {
        command.env("GIT_INDEX_FILE", index);
    }
    let output = bounded(command).map_err(|_| format!("recovery Git {} unavailable", args[0]))?;
    if !output.status.success() {
        return Err(format!("recovery Git {} failed", args[0]));
    }
    String::from_utf8(output.stdout)
        .map(|value| value.trim().to_owned())
        .map_err(|_| format!("recovery Git {} returned invalid output", args[0]))
}

struct IndexLock(Option<PathBuf>);

impl Drop for IndexLock {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = fs::remove_file(path);
        }
    }
}

/// Reserve the real index while a checked update is prepared in a disposable index.
fn install_clean_index(
    repo: &Path,
    branch: &str,
    head: &str,
    saved: &str,
    staged: &str,
) -> Result<(), String> {
    let path = PathBuf::from(git(
        repo,
        &["rev-parse", "--path-format=absolute", "--git-path", "index"],
        None,
    )?);
    let mut lock_path = OsString::from(path.as_os_str());
    lock_path.push(".lock");
    let lock_path = PathBuf::from(lock_path);
    let mut record = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lock_path)
        .map_err(|_| "checkout index busy; recovery branch retained")?;
    let mut lock = IndexLock(Some(lock_path.clone()));
    let scratch = tempfile::tempdir().map_err(|e| e.to_string())?;
    let alternate = scratch.path().join("index");
    // The scratch index is data and needs its own private checkout-local inode.
    let mut original = fs::File::open(&path).map_err(|e| e.to_string())?;
    let mut copy = fs::File::create(&alternate).map_err(|e| e.to_string())?;
    std::io::copy(&mut original, &mut copy).map_err(|e| e.to_string())?;
    drop(copy);

    if git(repo, &["write-tree"], Some(&alternate))? != staged
        || git(repo, &["rev-parse", "HEAD"], None)? != head
        || git(repo, &["symbolic-ref", "--quiet", "--short", "HEAD"], None)? != branch
    {
        return Err("concurrent index or HEAD change; recovery branch retained".into());
    }

    // The two-tree update uses the saved worktree tree as its expected old state.
    // An alternate index lets Git reject files that changed since the snapshot.
    git(repo, &["read-tree", saved], Some(&alternate))?;
    git(repo, &["update-index", "--refresh"], Some(&alternate))
        .and_then(|_| {
            git(
                repo,
                &["read-tree", "-m", "-u", saved, head],
                Some(&alternate),
            )
        })
        .map_err(|error| format!("concurrent worktree change or unreadable checkout; {error}"))?;
    let clean = fs::read(&alternate).map_err(|e| e.to_string())?;
    record
        .write_all(&clean)
        .and_then(|_| record.sync_all())
        .map_err(|e| e.to_string())?;
    drop(record);
    fs::rename(lock_path, path).map_err(|e| e.to_string())?;
    lock.0 = None;
    Ok(())
}

/// Keep the original HEAD, staged tree, and tracked worktree tree on a recovery branch.
pub(super) fn tracked(repo: &Path, branch: &str) -> Result<(), String> {
    let head = git(repo, &["rev-parse", "HEAD"], None)?;
    let saved = git(repo, &["stash", "create", "Host checkout recovery"], None)?;
    if saved.is_empty() || git(repo, &["rev-parse", &format!("{saved}^1")], None)? != head {
        return Err("missing tracked recovery evidence".into());
    }
    let staged = git(repo, &["rev-parse", &format!("{saved}^2^{{tree}}")], None)?;
    let recovery = format!("refs/heads/recovery/repo-sync/{saved}");
    if text(repo, &["rev-parse", "--verify", &recovery])
        .ok()
        .as_deref()
        != Some(saved.as_str())
    {
        git(
            repo,
            &["update-ref", &recovery, &saved, &"0".repeat(head.len())],
            None,
        )?;
    }
    if git(repo, &["rev-parse", "--verify", &recovery], None)? != saved {
        return Err("recovery branch verification failed".into());
    }
    println!("RECOVERY {recovery}");
    install_clean_index(repo, branch, &head, &saved, &staged)
}
