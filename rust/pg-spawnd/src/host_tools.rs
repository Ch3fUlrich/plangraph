//! Local host maintenance commands.
use pg_worker_core::cargo_build_target;
use pg_worker_core::{cargo_cache, disk_hygiene::Report, disk_runtime};
use std::{
    fs,
    io::{self, Write},
    path::Path,
    process::Command,
    time::Duration,
};

const WSL_GUARD_USAGE: &str = "Usage: pg-spawnd host wsl-cache-guard [--min-free-mb N]";
const HOST_USAGE: &str = "Usage: pg-spawnd host <work-disk|build-target|startup-writability|post-run-cargo|wsl-cache-guard|check-spawn-host>";

pub(crate) fn execute(args: &[String], out: &mut dyn Write) -> Result<(), String> {
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let line = match args.as_slice() {
        ["check-spawn-host", name] => {
            if name.trim().is_empty() {
                return Err("host must be a nonempty string".into());
            }
            serde_json::to_string(&pg_spawnd::host_policy::named_spawn_refusal(name))
                .map_err(|error| error.to_string())?
        }
        ["work-disk"] => {
            let (root, _) = pg_worker_core::work_disks::worktree_disk()
                .map_err(|error| error.to_string())?
                .ok_or("disk_low: no worktree mounts configured")?;
            let path = root.to_str().ok_or("worktree root is not UTF-8")?;
            serde_json::to_string(path).map_err(|error| error.to_string())?
        }
        ["build-target"] | ["build-target", "--pin"] => {
            let placement = if args.len() == 2 {
                let pin = cargo_build_target::inherited_pin()
                    .map_err(|e| e.to_string())?
                    .ok_or("disk_low: invalid admitted cargo target")?;
                pin.revalidate().map_err(|e| e.to_string())?;
                pin
            } else {
                cargo_build_target::resolve(None).map_err(|e| e.to_string())?
            };
            serde_json::to_string(&placement).map_err(|e| e.to_string())?
        }
        ["startup-writability"] => startup_writability(None),
        ["startup-writability", "--state", state] => startup_writability(Some(state)),
        ["build-target", "--inventory"] => {
            let (mounts, skipped) = cargo_build_target::inventory();
            let shared = cargo_cache::shared_cache_roots().map_err(|e| e.to_string())?;
            let home = std::env::var_os("HOME").ok_or("HOME required for inventory")?;
            let fallback = cargo_cache::review_fallback_primary(&shared[0], Path::new(&home));
            serde_json::json!({"shared": shared, "review_fallback": fallback, "mounts": mounts, "skipped": skipped}).to_string()
        }
        ["post-run-cargo"] => {
            let report = post_run_cargo().map_err(|e| e.to_string())?;
            serde_json::to_string(&report).map_err(|error| error.to_string())?
        }
        ["wsl-cache-guard", "--help" | "-h"] => WSL_GUARD_USAGE.into(),
        ["wsl-cache-guard"] => wsl_guard(pg_worker_core::wsl::CACHE_GUARD_FLOOR_MB)?,
        ["wsl-cache-guard", "--min-free-mb", value] => {
            let min = value
                .parse::<u64>()
                .ok()
                .filter(|&min| min > 0)
                .ok_or("--min-free-mb requires a positive integer")?;
            wsl_guard(min)?
        }
        ["wsl-cache-guard", ..] => return Err(WSL_GUARD_USAGE.into()),
        _ => return Err(HOST_USAGE.into()),
    };
    writeln!(out, "{line}").map_err(|error| error.to_string())
}

fn startup_writability(state: Option<&str>) -> String {
    let run_root_ok = crate::state::resolve_state(state, |key| std::env::var_os(key))
        .is_ok_and(|root| probe_directory(&root).is_ok());
    let target_dir_ok = cargo_build_target::resolve_child()
        .is_ok_and(|placement| probe_directory(&placement.primary).is_ok());
    serde_json::json!({"run_root_ok": run_root_ok, "target_dir_ok": target_dir_ok}).to_string()
}

fn probe_directory(target: &Path) -> io::Result<()> {
    // Startup can create missing directories. Check the closest existing parent
    // without creating the cache or following a broken symlink to a different filesystem.
    let target = std::path::absolute(target)?;
    for directory in target.ancestors() {
        match fs::symlink_metadata(directory) {
            Ok(_) => return tempfile::NamedTempFile::new_in(directory)?.close(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "no existing directory parent",
    ))
}

fn post_run_cargo() -> io::Result<Report> {
    use cargo_build_target::Placement;
    let cwd = std::env::current_dir()?;
    if let Some(pin) = cargo_build_target::inherited_pin()? {
        return disk_runtime::post_run_cargo(&cwd, &pin);
    }
    let (mounts, skipped) = cargo_build_target::inventory();
    let mut shared = cargo_cache::shared_cache_roots()?;
    for mount in mounts
        .iter()
        .map(|row| &row.mount)
        .chain(skipped.iter().map(|row| &row.mount))
    {
        shared.retain(|path| !cargo_cache::under_roots(path, &[mount]));
    }
    let mut report = Report::default();
    for row in skipped {
        let (mount, reason) = (row.mount.display(), row.reason.unwrap_or_default());
        report.skipped.push(format!("{mount}: {reason}"));
    }
    let mut targets: Vec<_> = shared.into_iter().map(Placement::legacy).collect();
    for row in mounts {
        if !row.writable {
            let mount = row.mount.display();
            report
                .skipped
                .push(format!("{mount}: work mount is not writable"));
            continue;
        }
        targets.push(Placement {
            mount: Some(row.mount),
            device: Some(row.device),
            inode: Some(row.inode),
            free_bytes: Some(0),
            total_bytes: Some(0),
            samples: Some(vec![]),
            ..Placement::legacy(row.primary)
        });
    }
    let mut seen = std::collections::HashSet::new();
    for pin in targets {
        let path = &pin.primary;
        let key = path.canonicalize().unwrap_or_else(|_| path.clone());
        if !seen.insert(key) {
            continue;
        }
        match disk_runtime::post_run_cargo(&cwd, &pin) {
            Ok(row) => {
                report.freed_bytes = report.freed_bytes.saturating_add(row.freed_bytes);
                report.actions.extend(row.actions);
                report.skipped.extend(row.skipped);
            }
            Err(error) => report
                .skipped
                .push(format!("{}: {error}", pin.primary.display())),
        }
    }
    Ok(report)
}

fn windows_free_mb() -> io::Result<u64> {
    let powershell =
        Path::new("/mnt/c/Windows/System32").join("WindowsPowerShell/v1.0/powershell.exe");
    let bytes = pg_worker_core::host_command::output(
        Command::new(powershell).args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "(Get-CimInstance -ClassName Win32_OperatingSystem -ErrorAction Stop).FreePhysicalMemory",
        ]),
        Duration::from_secs(20),
    )?;
    let kb = std::str::from_utf8(&bytes)
        .map_err(io::Error::other)?
        .trim()
        .parse::<u64>()
        .map_err(io::Error::other)?;
    Ok(kb / 1024)
}

fn drop_page_cache() -> io::Result<()> {
    pg_worker_core::host_command::output(
        &mut Command::new("/usr/bin/sync"),
        Duration::from_secs(60),
    )?;
    fs::OpenOptions::new()
        .write(true)
        .open("/proc/sys/vm/drop_caches")?
        .write_all(b"1\n")
}

fn wsl_guard(min: u64) -> Result<String, String> {
    let release = fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
    if !pg_worker_core::wsl::is_wsl(&release) {
        return Ok("wsl-cache-guard status=skipped reason=not-wsl".into());
    }
    reclaim(min, windows_free_mb, drop_page_cache)
        .map_err(|error| format!("wsl-cache-guard drop-caches failed: {error}"))
}

fn reclaim(
    min: u64,
    mut memory: impl FnMut() -> io::Result<u64>,
    drop: impl FnOnce() -> io::Result<()>,
) -> io::Result<String> {
    let before = match memory() {
        Ok(before) => before,
        Err(error) => {
            return Ok(format!(
                "wsl-cache-guard status=skipped reason=interop-unavailable error={error}"
            ));
        }
    };
    if before >= min {
        return Ok(format!(
            "wsl-cache-guard status=healthy before_free_mb={before} min_free_mb={min}"
        ));
    }
    drop().map_err(|error| io::Error::other(format!("before_free_mb={before}: {error}")))?;
    let after = match memory() {
        Ok(after) => format!("after_free_mb={after}"),
        Err(error) => format!("after_free_mb=unknown reason=interop-unavailable error={error}"),
    };
    Ok(format!("wsl-cache-guard status=dropped-page-cache before_free_mb={before} min_free_mb={min} {after}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_guard_skips_failed_interop_and_honors_the_floor() {
        let never = || panic!("page cache should not be dropped");
        let result = reclaim(20, || Err(io::Error::other("fixture unavailable")), never).unwrap();
        assert!(result.contains("reason=interop-unavailable"), "{result}");
        let result = reclaim(20, || Ok(20), never).unwrap();
        assert!(result.contains("status=healthy"), "{result}");
    }

    #[test]
    fn cache_guard_resamples_after_dropping_only_below_the_floor() {
        let mut samples = [19, 32].into_iter();
        let called = std::cell::Cell::new(false);
        let result = reclaim(
            20,
            || {
                let sample = samples.next().unwrap();
                assert_eq!(called.get(), sample == 32);
                Ok(sample)
            },
            || {
                called.set(true);
                Ok(())
            },
        )
        .unwrap();
        assert!(
            result.contains("before_free_mb=19 min_free_mb=20 after_free_mb=32"),
            "{result}"
        );
    }
}
