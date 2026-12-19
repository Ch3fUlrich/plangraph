//! Resolve the native writer executable before starting a run.
use pg_worker_core::wsl::mount_context;
use std::{
    fs,
    path::{Path, PathBuf},
};

fn require_native(path: &Path, is_wsl: bool, mountinfo: &str) -> Result<(), String> {
    if pg_worker_core::wsl::windows_mount(path, is_wsl, mountinfo) {
        return Err(format!(
            "tool_wrong_platform: codex at {} is on a WSL Windows drive; export PATH=\"$HOME/.local/bin:$PATH\" with Linux Codex installed",
            path.display()
        ));
    }
    Ok(())
}

fn checked_path(
    path: PathBuf,
    check: impl Fn(&Path) -> Result<(), String>,
) -> Result<PathBuf, String> {
    check(&path)?;
    let canonical = fs::canonicalize(&path).map_err(|e| format!("tool_missing: codex: {e}"))?;
    check(&canonical)?;
    // Preserve npm's selected symlink path while checking its actual target.
    Ok(path)
}

pub(crate) fn resolve(path: &std::ffi::OsStr, cwd: &Path) -> Result<PathBuf, String> {
    for directory in std::env::split_paths(path) {
        let candidate = cwd.join(directory).join("codex");
        if !candidate.is_file() {
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if candidate
                .metadata()
                .map_err(|e| e.to_string())?
                .permissions()
                .mode()
                & 0o111
                == 0
            {
                continue;
            }
        }
        let (is_wsl, mountinfo) = mount_context();
        return checked_path(
            std::path::absolute(candidate).map_err(|e| e.to_string())?,
            |path| require_native(path, is_wsl, &mountinfo),
        );
    }
    Err("tool_missing: codex not found on PATH".into())
}

#[cfg(test)]
#[path = "native_writer_tool_tests.rs"]
mod tests;
