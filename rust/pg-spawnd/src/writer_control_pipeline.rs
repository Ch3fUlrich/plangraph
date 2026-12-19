//! Owner-local writer and checkout reservations.
use super::directory;
use pg_worker_core::lockfile;
use serde_json::Value;
#[cfg(target_os = "linux")]
use std::fs;
use std::path::Path;

/// Check the per-run supervisor independently of checkout reservations.
pub(super) fn supervisor_lock(record: &Path) -> Result<Option<lockfile::LockGuard>, String> {
    lockfile::try_lock(&directory(record)?.join("writer-supervisor.lock"))
        .map_err(|e| e.to_string())
}

/// The per-record supervisor lock and the checkout lock held by that pipeline.
#[derive(Debug)]
pub(crate) struct SupervisorGuard {
    _owner: lockfile::LockGuard,
    checkout: Option<(std::path::PathBuf, lockfile::LockGuard)>,
}

impl SupervisorGuard {
    /// Bind the pipeline before creating or changing its worktree.
    pub(crate) fn bind_worktree(&mut self, cwd: &Path) -> Result<(), String> {
        use sha2::{Digest, Sha256};
        if !cwd.is_absolute() {
            return Err("writer checkout path is not absolute".into());
        }
        let checkout = match cwd.canonicalize() {
            Ok(path) => path,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let parent = cwd.parent().ok_or("writer checkout parent missing")?;
                let name = cwd.file_name().ok_or("writer checkout name missing")?;
                parent
                    .canonicalize()
                    .map_err(|error| error.to_string())?
                    .join(name)
            }
            Err(error) => return Err(error.to_string()),
        };
        if let Some((held, _)) = &self.checkout {
            return if held == &checkout {
                Ok(())
            } else {
                Err("writer checkout changed under its supervisor".into())
            };
        }
        let parent = checkout.parent().ok_or("writer checkout parent missing")?;
        let digest = Sha256::digest(checkout.as_os_str().as_encoded_bytes());
        let path = parent.join(format!(".plangraph-writer-clone-{digest:x}.lock"));
        let guard = lockfile::try_lock(&path)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| format!("writer_clone_busy: {}", checkout.display()))?;
        self.checkout = Some((checkout, guard));
        Ok(())
    }

    /// Transfer the locks together to the batch-step lifetime owner.
    #[cfg(target_os = "linux")]
    pub(crate) fn into_locks(self) -> (lockfile::LockGuard, Option<lockfile::LockGuard>) {
        (self._owner, self.checkout.map(|(_, lock)| lock))
    }
}

/// Reserve the saved native worktree along with the run-specific supervisor record.
pub(crate) fn supervisor_guard(record: &Path) -> Result<SupervisorGuard, String> {
    use pg_spawnd::record_file::{read_json, ReadError};
    let owner = supervisor_lock(record)?.ok_or("writer supervisor is still active")?;
    let mut guard = SupervisorGuard {
        _owner: owner,
        checkout: None,
    };
    match read_json(record) {
        Ok(row)
            if row["run_kind"] == "native-codex"
                && !pg_worker_core::run::review_signal::is_origin_copy(&row) =>
        {
            if let Some(cwd) = row["cwd"].as_str() {
                guard.bind_worktree(Path::new(cwd))?;
            }
        }
        Err(ReadError::Invalid) => return Err("writer supervisor record is unreadable".into()),
        _ => {}
    }
    Ok(guard)
}

/// Terminal receipts with survivors never count as a completed stop.
pub(super) fn surviving_writer_processes(run: &Value) -> bool {
    if run["survivors"]
        .as_array()
        .is_some_and(|pids| !pids.is_empty())
        || [run["reason"].as_str(), run["terminal_error"].as_str()]
            .into_iter()
            .flatten()
            .any(|reason| reason.starts_with("kill_incomplete"))
    {
        return true;
    }
    #[cfg(target_os = "linux")]
    if let (Some(pid), Some(start)) = (run["pid"].as_u64(), run["pid_start"].as_u64()) {
        match fs::read_to_string(format!("/proc/{pid}/stat")) {
            Ok(stat) => {
                return pg_worker_core::run::group_unix::parse_stat(&stat).is_none_or(
                    |(state, _, observed)| start == observed && !matches!(state, 'Z' | 'X'),
                )
            }
            Err(error) => return error.kind() != std::io::ErrorKind::NotFound,
        }
    }
    false
}
