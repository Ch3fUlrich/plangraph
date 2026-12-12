//! Site-wide filesystem and repository protection for automated cleaners.
use crate::workspace_launch::git_worktree_path;
use globset::{GlobBuilder, GlobMatcher};
use std::{
    collections::BTreeSet,
    env, fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

const DEFAULT_PROJECTS: &[&str] = &["basic-analysis", "basic_analysis"];

pub struct Policy {
    names: BTreeSet<String>,
    globs: Vec<ProtectedGlob>,
}

struct ProtectedGlob {
    roots: [PathBuf; 2],
    suffix: GlobMatcher,
}

impl ProtectedGlob {
    /// Match the glob relative to either spelling of its literal prefix.
    fn matches(&self, path: &Path) -> bool {
        self.roots.iter().any(|root| {
            path.strip_prefix(root)
                .is_ok_and(|suffix| self.suffix.is_match(suffix))
        })
    }

    /// A subtree can only contain a match if it intersects a literal prefix.
    fn intersects(&self, path: &Path) -> bool {
        self.roots
            .iter()
            .any(|root| root.starts_with(path) || path.starts_with(root))
    }
}

impl Policy {
    /// Load the additive site list. Missing configuration keeps the default protection.
    pub fn load() -> io::Result<Self> {
        let config = crate::cargo_pool::cap_config_file()
            .map(|path| path.with_file_name("protected-projects.json"));
        let extra = match config.as_deref().map(fs::read).transpose() {
            Ok(Some(bytes)) => serde_json::from_slice::<Vec<String>>(&bytes)
                .map_err(|_| io::Error::other("invalid protected-projects.json"))?,
            Ok(None) => vec![],
            Err(error) if error.kind() == io::ErrorKind::NotFound => vec![],
            Err(error) => return Err(error),
        };
        Self::from_entries(extra)
    }

    /// Compile absolute path globs and exact repository names.
    fn from_entries(extra: Vec<String>) -> io::Result<Self> {
        let mut policy = Self {
            names: DEFAULT_PROJECTS
                .iter()
                .copied()
                .map(str::to_owned)
                .collect(),
            globs: vec![],
        };
        for entry in extra {
            let path = git_worktree_path(Path::new(&entry));
            if path.is_absolute() {
                let prefix = path
                    .components()
                    .take_while(|component| {
                        !component
                            .as_os_str()
                            .to_string_lossy()
                            .contains(['*', '?', '{', '['])
                    })
                    .collect::<PathBuf>();
                let suffix = path
                    .strip_prefix(&prefix)
                    .expect("literal prefix came from the path")
                    .to_string_lossy();
                #[cfg(windows)]
                let suffix = suffix.replace('\\', "/");
                let suffix = GlobBuilder::new(&suffix)
                    .literal_separator(true)
                    .backslash_escape(false)
                    .build()
                    .map_err(|_| io::Error::other("invalid protected project glob"))?
                    .compile_matcher();
                let resolved = prefix
                    .canonicalize()
                    .map(|path| git_worktree_path(&path))
                    .unwrap_or_else(|_| prefix.clone());
                policy.globs.push(ProtectedGlob {
                    roots: [prefix, resolved],
                    suffix,
                });
            } else if !entry.is_empty()
                && entry
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
                && !matches!(entry.as_str(), "." | "..")
            {
                policy.names.insert(entry.to_ascii_lowercase());
            } else {
                return Err(io::Error::other(
                    "expected a repository name or absolute path glob",
                ));
            }
        }
        Ok(policy)
    }

    /// Check a repository name from a path, including bare repositories ending in .git.
    fn named(&self, name: &str) -> bool {
        let lower = name.to_ascii_lowercase();
        self.names
            .contains(lower.strip_suffix(".git").unwrap_or(&lower))
    }

    /// Refuse a verified push destination that names a protected owner.
    pub fn protects_remote(&self, remote: &crate::lane_repo::RepoId) -> bool {
        if remote.host.is_empty() && self.protects_path(Path::new(&remote.path)) {
            return true;
        }
        remote
            .path
            .rsplit(['/', '\\'])
            .next()
            .is_some_and(|name| self.named(name))
    }

    /// Check a path and its ancestors as written and after symlink resolution.
    pub fn protects_path(&self, path: &Path) -> bool {
        let matches = |path: &Path| {
            path.ancestors().any(|ancestor| {
                ancestor
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| self.named(name))
                    || self.globs.iter().any(|glob| glob.matches(ancestor))
            })
        };
        matches(&git_worktree_path(path))
            || path
                .canonicalize()
                .is_ok_and(|resolved| matches(&git_worktree_path(&resolved)))
    }

    /// Check the owner, including a linked checkout's common directory and origin repository name.
    pub fn protects_repo(&self, repo: &Path) -> io::Result<bool> {
        if self.protects_path(repo) {
            return Ok(true);
        }
        if !checkout_marker(repo)? && !repo.join("HEAD").try_exists()? {
            return Ok(false);
        }
        let run = |args: &[&str]| {
            crate::host_command::capture(
                crate::workspace_resolver::git_command(repo).args(args),
                Duration::from_secs(2),
            )
        };
        let common = run(&["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
        if !common.status.success() {
            return Err(io::Error::other("cleanup repository identity unavailable"));
        }
        let common = std::str::from_utf8(&common.stdout)
            .map_err(|_| io::Error::other("cleanup repository path is not UTF-8"))?;
        if self.protects_path(Path::new(common.trim_end_matches(['\r', '\n']))) {
            return Ok(true);
        }
        let origin = run(&["config", "--local", "--get", "remote.origin.url"])?;
        if origin.status.code() == Some(1) {
            return Ok(false);
        }
        if !origin.status.success() {
            return Err(io::Error::other("cleanup origin identity unavailable"));
        }
        let url = String::from_utf8_lossy(&origin.stdout);
        let name = url
            .trim()
            .trim_end_matches(['/', '\\'])
            .rsplit(['/', '\\', ':'])
            .next()
            .unwrap_or_default();
        Ok(self.named(name))
    }

    /// Refuse a protected path, owner, or a configured path-glob match within a removal tree.
    pub fn check(&self, path: &Path, repo: Option<&Path>) -> io::Result<()> {
        if self.protects_path(path)
            || repo
                .map(|repo| self.protects_repo(repo))
                .transpose()?
                .unwrap_or(false)
        {
            return Err(protected());
        }
        let resolved = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let resolved = git_worktree_path(&resolved);
        if self.globs.iter().any(|glob| glob.intersects(&resolved)) {
            self.check_subtree(&resolved)?;
        }
        Ok(())
    }

    /// Check only the configured path-glob subtrees that can intersect this removal.
    fn check_subtree(&self, root: &Path) -> io::Result<()> {
        let mut pending = vec![root.to_path_buf()];
        while let Some(path) = pending.pop() {
            if self.globs.iter().any(|glob| glob.matches(&path)) {
                return Err(protected());
            }
            match fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_dir() => (),
                Ok(_) => continue,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            }
            for entry in fs::read_dir(path)? {
                let path = entry?.path();
                if self.globs.iter().any(|glob| glob.intersects(&path)) {
                    pending.push(path);
                }
            }
        }
        Ok(())
    }
}

/// Use the same refusal text for all project protection checks.
pub(crate) fn protected() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, "protected project")
}

/// Distinguish a real checkout marker from an empty sandbox placeholder directory.
fn checkout_marker(path: &Path) -> io::Result<bool> {
    let marker = path.join(".git");
    match marker.metadata() {
        Ok(meta) if meta.is_file() => Ok(true),
        Ok(meta) if meta.is_dir() => marker.join("HEAD").try_exists(),
        Ok(_) => Ok(false),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Return the nearest checkout enclosing a candidate, including linked worktrees.
pub(crate) fn enclosing_repo(path: &Path) -> io::Result<Option<&Path>> {
    for parent in path.ancestors() {
        if checkout_marker(parent)? {
            return Ok(Some(parent));
        }
    }
    Ok(None)
}

/// Resolve the host state directory when a command does not accept an explicit state.
pub(crate) fn site_state() -> io::Result<PathBuf> {
    env::var_os("PLANGRAPH_SPAWN_STATE")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os("XDG_STATE_HOME")
                .filter(|v| !v.is_empty())
                .map(|p| PathBuf::from(p).join("plangraph"))
        })
        .or_else(|| {
            env::var_os("HOME")
                .or_else(|| env::var_os("USERPROFILE"))
                .map(|p| PathBuf::from(p).join(".local/state/plangraph"))
        })
        .ok_or_else(|| io::Error::other("cleanup state unavailable"))
}

/// Journal authorization before mutation so even interrupted recursive removals leave a record.
pub fn remove<T>(
    path: &Path,
    repo: Option<&Path>,
    state: Option<&Path>,
    rule: &str,
    operation: impl FnOnce() -> io::Result<T>,
) -> io::Result<T> {
    Policy::load()?.check(path, repo)?;
    let default;
    let state = match state {
        Some(state) => state,
        None => {
            default = site_state()?;
            &default
        }
    };
    let journal = state.join("cleanup.ndjson");
    let log = |event| {
        let mut line = serde_json::to_vec(&serde_json::json!({
            "event": event,
            "path": path.to_string_lossy(),
            "repo": repo.map(Path::to_string_lossy),
            "rule": rule,
            "time": chrono::Utc::now().to_rfc3339(),
        }))?;
        line.push(b'\n');
        crate::run::record_io::append_private(&journal, &line)
    };
    log("removal-started")?;
    let result = operation();
    log(if result.is_ok() {
        "removed"
    } else {
        "removal-failed"
    })?;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A matching item beneath the proposed removal protects the entire operation.
    #[test]
    fn protected_glob_keeps_an_ancestor_and_its_matching_subtree() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("build");
        let protected = root.join("clone-a/keep");
        fs::create_dir_all(&protected).unwrap();
        let config = format!("{}/clone-*/keep", root.display());
        let policy = Policy::from_entries(vec![config, "extra-project".into()]).unwrap();
        assert!(policy.check(&root, None).is_err());
        assert!(policy.check(&protected, None).is_err());
        assert!(policy.check(&root.join("clone-a/remove"), None).is_ok());
        assert!(policy.protects_path(&tmp.path().join("extra-project/file")));
        assert!(policy.protects_path(&tmp.path().join(DEFAULT_PROJECTS[0]).join("artifact")));
        assert!(Policy::from_entries(vec!["relative/ambiguous".into()]).is_err());
    }

    /// A configured alias must protect the same subtree when a cleaner uses its resolved path.
    #[cfg(unix)]
    #[test]
    fn protected_glob_keeps_the_subtree_when_the_configured_prefix_is_a_symlink() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("build");
        let protected = root.join("clone-a/keep");
        fs::create_dir_all(&protected).unwrap();
        let alias = tmp.path().join("alias");
        std::os::unix::fs::symlink(&root, &alias).unwrap();
        let config = format!("{}/clone-*/keep", alias.display());
        let policy = Policy::from_entries(vec![config]).unwrap();
        assert!(policy.check(&root, None).is_err());
        assert!(policy.check(&protected, None).is_err());
        assert!(policy.check(&root.join("clone-a/remove"), None).is_ok());
    }

    /// An empty .git mount placeholder is unrelated to the cache beneath it.
    #[test]
    fn protected_cleanup_ignores_an_empty_git_placeholder() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir(tmp.path().join(".git")).unwrap();
        let target = tmp.path().join("shared/cargo-target");
        fs::create_dir_all(&target).unwrap();
        assert_eq!(enclosing_repo(&target).unwrap(), None);
        assert!(!Policy::load().unwrap().protects_repo(tmp.path()).unwrap());
    }

    /// Journal I/O must be available before a cleaner can mutate anything.
    #[test]
    fn protected_cleanup_keeps_data_when_the_journal_cannot_be_opened() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("candidate");
        fs::write(&path, "keep").unwrap();
        let state = tmp.path().join("state-file");
        fs::write(&state, "not a directory").unwrap();
        let result = remove(&path, None, Some(&state), "fixture", || {
            fs::remove_file(&path)
        });
        assert!(result.is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "keep");
    }
}
