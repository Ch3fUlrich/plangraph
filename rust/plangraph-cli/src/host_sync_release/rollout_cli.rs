//! Host rollout command dispatch and per-cycle output.
use super::super::{object_id, Env};
use super::{markers, oversight, redact, Config, Cycle};
use std::{
    ffi::OsString,
    fs::File,
    io,
    path::{Path, PathBuf},
};

/// Resolve the host-local policy shared by the timer and readback.
pub(super) fn policy_path(home: &Path, xdg_config: Option<&Path>) -> PathBuf {
    xdg_config
        .map(Path::to_path_buf)
        .unwrap_or_else(|| home.join(".config"))
        .join("plangraph/host-sync.json")
}

/// Dispatch release cycles and operator overrides.
pub(in crate::host_sync) fn run(args: &[OsString]) -> i32 {
    match args {
        [verb, rest @ ..] if verb == "run" => run_cycle(rest),
        [verb, rest @ ..] if verb == "--clear-bad" => clear_bad(rest),
        _ => 2,
    }
}

/// Read the configured rollout policy, including the store shared with the fleet.
fn read_config(path: &Path) -> io::Result<Config> {
    File::open(path).and_then(|file| serde_json::from_reader(file).map_err(io::Error::other))
}

/// Validate the override arguments before opening any rollout state.
fn clear_bad(args: &[OsString]) -> i32 {
    let parsed = match args {
        [repo, head, flag, reason, config @ ..]
            if flag == "--reason" && !repo.is_empty() && config.len() <= 1 =>
        {
            head.to_str()
                .filter(|head| object_id(head))
                .zip(
                    reason
                        .to_str()
                        .map(str::trim)
                        .filter(|reason| !reason.is_empty()),
                )
                .map(|(head, reason)| (Path::new(repo), head, reason, config.first()))
        }
        _ => None,
    };
    let Some((repo, head, reason, config_path)) = parsed else {
        eprintln!("usage: host-sync --clear-bad REPO FULL_HEAD --reason TEXT [CONFIG]");
        return 2;
    };
    let env = Env::from_process();
    let Some(home) = &env.home else {
        eprintln!("FAIL host-sync configuration: HOME is not set");
        return 2;
    };
    let path = config_path.map_or_else(
        || policy_path(home, env.xdg_config_home.as_deref()),
        PathBuf::from,
    );
    let result = read_config(&path)
        .map_err(|error| format!("configuration: {error}"))
        .and_then(|config| markers::clear(&config, repo, head, reason));
    match result {
        Ok(()) => {
            println!("Cleared host-sync health markers for {head}");
            0
        }
        Err(error) => {
            eprintln!("FAIL host-sync clear-bad: {}", redact::redact(&error));
            1
        }
    }
}

/// Run one timer cycle with the local rollout policy or an explicit config.
fn run_cycle(args: &[OsString]) -> i32 {
    let env = Env::from_process();
    let Some(home) = &env.home else {
        eprintln!("FAIL host-sync configuration: HOME is not set");
        return 2;
    };
    let (dry_run, path) = match args {
        [] => (false, None),
        [flag] if flag == "--dry-run" => (true, None),
        [path] if !path.to_string_lossy().starts_with("--") => (false, Some(path)),
        [flag, path] if flag == "--dry-run" && !path.to_string_lossy().starts_with("--") => {
            (true, Some(path))
        }
        [path, flag] if flag == "--dry-run" && !path.to_string_lossy().starts_with("--") => {
            (true, Some(path))
        }
        _ => {
            eprintln!("usage: host-sync run [--dry-run] [CONFIG]");
            return 2;
        }
    };
    let path = path.map_or_else(
        || policy_path(home, env.xdg_config_home.as_deref()),
        PathBuf::from,
    );
    if dry_run {
        println!("DRY-RUN configuration {}", path.display());
    }
    let config = read_config(&path);
    let config = match config {
        Ok(config) => config,
        Err(error) => {
            let error = error.to_string();
            eprintln!("FAIL host-sync configuration: {error}");
            if !dry_run {
                if let Err(error) = oversight::release_failure(
                    home,
                    env.host_name.as_deref().unwrap_or("local"),
                    "unknown",
                    "configuration",
                    &error,
                ) {
                    eprintln!("FAIL host-sync inbox: {error}");
                }
            }
            return 1;
        }
    };
    let mut cycle = Cycle {
        config: &config,
        home,
        sha: "unknown".into(),
        step: "configuration",
        dry_run,
    };
    match cycle.run() {
        Ok(Some(release)) => {
            println!("at {} installed {release}", cycle.sha);
            0
        }
        Ok(None) => 0,
        Err(error) => {
            if dry_run {
                eprintln!(
                    "FAIL dry-run {}: {}",
                    cycle.step,
                    super::redact::redact(&error)
                );
            } else {
                cycle.finding(cycle.step, &error);
            }
            1
        }
    }
}
