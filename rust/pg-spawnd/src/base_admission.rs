//! Shared observations about the upstream required by writer base admission.
use std::{path::Path, time::Duration};

pub(crate) const NO_ORIGIN_MAIN: &str = "no_origin_main";
pub(crate) const MISSING_MAIN: &str = "base_stale: no_origin_main";

/// Determine whether Git listed its conventional upstream remote.
pub(crate) fn lacks_origin(remotes: &str) -> bool {
    !remotes.lines().any(|remote| remote == "origin")
}

/// Refuse a real checkout with no origin. Let the placement owner handle other Git failures.
pub(crate) fn checkout_lacks_origin(cwd: &Path) -> bool {
    let mut git = pg_worker_core::workspace_resolver::git_command(cwd);
    git.arg("remote");
    pg_worker_core::host_command::output(&mut git, Duration::from_secs(10))
        .is_ok_and(|out| lacks_origin(&String::from_utf8_lossy(&out)))
}
