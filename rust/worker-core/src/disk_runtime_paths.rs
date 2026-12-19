//! Working directories and file references used by the sweep and the process reader.
use super::resolve_processes;
#[cfg(target_os = "linux")]
use crate::disk_hygiene::HygieneInventory;
#[cfg(target_os = "linux")]
use std::time::Instant;
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

/// Process names that mark a running build.
const BUILD_TOOLS: [&str; 11] = [
    "cargo", "rustc", "rustdoc", "cc", "gcc", "clang", "ld", "npm", "make", "cmake", "ninja",
];

/// Read cwd references, failing closed if a surviving process cannot be inspected.
pub fn processes_direct() -> io::Result<(Vec<PathBuf>, bool)> {
    scan_process_paths(Path::new("/proc"), false)
}

/// Read cwd, executable, root and descriptor paths with the same completeness requirement.
pub fn process_references_direct() -> io::Result<(Vec<PathBuf>, bool)> {
    scan_process_paths(Path::new("/proc"), true)
}

/// Keep paths only for processes that survive the scan with the same identity.
pub(super) fn scan_process_paths(
    root: &Path,
    references: bool,
) -> io::Result<(Vec<PathBuf>, bool)> {
    let mut paths = Vec::new();
    let mut building = false;
    for pid in process_dirs(root)? {
        let pid = pid?;
        #[cfg(target_os = "linux")]
        let Some(start) = start_time(&pid)?
        else {
            continue;
        };
        let previous = paths.len();
        let observed = scan_pid(&pid, references, &mut paths);
        #[cfg(target_os = "linux")]
        let gone = observed.as_ref().is_err_and(process_exited) || start_time(&pid)? != Some(start);
        #[cfg(not(target_os = "linux"))]
        let gone = observed.as_ref().is_err_and(vanished);
        if gone {
            paths.truncate(previous);
            continue;
        }
        building |= observed?;
    }
    Ok((paths, building))
}

/// Collect the paths of one process and report whether it is running a build.
fn scan_pid(pid: &Path, references: bool, paths: &mut Vec<PathBuf>) -> io::Result<bool> {
    let name = fs::read_to_string(pid.join("comm"))?;
    push_process_path(&pid.join("cwd"), paths)?;
    if references {
        push_process_path(&pid.join("exe"), paths)?;
        push_process_path(&pid.join("root"), paths)?;
        for fd in fs::read_dir(pid.join("fd"))? {
            match fd {
                Ok(fd) => push_process_path(&fd.path(), paths)?,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
    }
    Ok(BUILD_TOOLS.contains(&name.trim()))
}

/// Yield each numeric proc entry, preserving directory iteration errors.
pub(super) fn process_dirs(root: &Path) -> io::Result<impl Iterator<Item = io::Result<PathBuf>>> {
    Ok(fs::read_dir(root)?.filter_map(|entry| {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => return Some(Err(error)),
        };
        let name = entry.file_name();
        let numeric = name.as_encoded_bytes().iter().all(u8::is_ascii_digit);
        numeric.then(|| Ok(entry.path()))
    }))
}

/// Ignore non-path links and missing entries, such as a descriptor closed during enumeration.
fn push_process_path(path: &Path, output: &mut Vec<PathBuf>) -> io::Result<()> {
    match fs::read_link(path) {
        Ok(target) if target.is_absolute() => output.push(target),
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    Ok(())
}

/// Recognize an exited process or an entry that disappeared while scanning proc.
pub(super) fn vanished(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotFound || process_exited(error)
}

/// Recognize an explicit process-exit result from a proc operation.
pub(super) fn process_exited(error: &io::Error) -> bool {
    error.raw_os_error() == Some(libc::ESRCH)
}

/// Identify the live process, treating exited tasks that still have a PID as gone.
#[cfg(target_os = "linux")]
pub(super) fn start_time(pid: &Path) -> io::Result<Option<u64>> {
    let stat = match fs::read(pid.join("stat")) {
        Ok(stat) => stat,
        Err(error) if vanished(&error) => return Ok(None),
        Err(error) => return Err(error),
    };
    let field = stat.rsplit(|b| *b == b')').next().unwrap();
    let mut fields = std::str::from_utf8(field)
        .map_err(|_| crate::disk_hygiene::invalid_inventory())?
        .split_ascii_whitespace();
    // An unreaped zombie has no cwd, descriptors or environment to protect.
    if matches!(fields.next(), Some("Z" | "X" | "x")) {
        return Ok(None);
    }
    fields
        .nth(18)
        .and_then(|field| field.parse().ok())
        .map(Some)
        .ok_or_else(crate::disk_hygiene::invalid_inventory)
}

/// Linux reports denied access as either EACCES or EPERM.
pub(super) fn unreadable_process(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::PermissionDenied
}

/// Reader mode takes process evidence exclusively from the configured executable.
pub(super) fn reader_only() -> bool {
    std::env::var_os("PG_PROCESS_INVENTORY").is_some_and(|value| value == "reader")
}

/// Read process cwds directly or use the configured reader.
pub fn processes() -> io::Result<(Vec<PathBuf>, bool)> {
    if reader_only() {
        return read_processes(&[]);
    }
    resolve_processes(processes_direct(), || read_processes(&[]))
}

/// Read process path references directly or use the configured reader.
pub fn process_references() -> io::Result<(Vec<PathBuf>, bool)> {
    if reader_only() {
        return read_processes(&["--references"]);
    }
    resolve_processes(process_references_direct(), || {
        read_processes(&["--references"])
    })
}

/// Read the helper's path tuple and preserve the caller-facing paths and build flag.
fn read_processes(args: &[&str]) -> io::Result<(Vec<PathBuf>, bool)> {
    let bytes = crate::host_command::output(
        process_reader_command(&process_reader()?)?.args(args),
        Duration::from_secs(30),
    )?;
    decode_process_rows(&bytes)
}

/// Accept the original pair and fail closed on incomplete transitional tuples.
fn decode_process_rows(bytes: &[u8]) -> io::Result<(Vec<PathBuf>, bool)> {
    #[derive(serde::Deserialize)]
    struct Rows(Vec<PathBuf>, bool, #[serde(default)] usize);
    let Rows(paths, building, skipped) = serde_json::from_slice(bytes).map_err(io::Error::other)?;
    if skipped != 0 {
        return Err(unreadable_inventory(skipped));
    }
    if paths.iter().any(|p| !p.is_absolute()) {
        return Err(io::Error::other("invalid process path"));
    }
    Ok((paths, building))
}

/// Transitional tuple replies with missing processes are unsafe for path-only guards.
#[test]
fn legacy_cleanup_rejects_incomplete_reference_rows() {
    let error = decode_process_rows(br#"[["/known"],false,2]"#)
        .expect_err("incomplete references must fail closed");
    assert!(error.to_string().contains("2 unreadable processes"));
    assert!(decode_process_rows(br#"[["/known"],false,0]"#).is_ok());
    assert!(decode_process_rows(br#"[["/known"],false]"#).is_ok());
}

/// Report an incomplete process inventory without leaking paths or PIDs.
pub(crate) fn unreadable_inventory(skipped: usize) -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!("process inventory incomplete: {skipped} unreadable processes"),
    )
}

/// Use the absolute override or the binary installed by the user's host-sync.
pub(super) fn process_reader() -> io::Result<PathBuf> {
    if let Some(reader) = std::env::var_os("PG_PROCESS_CWD_READER") {
        return Ok(reader.into());
    }
    std::env::home_dir()
        .map(|home| home.join(".local/bin/pg-process-cwds"))
        .ok_or_else(|| io::Error::other("cannot find the home directory for the process reader"))
}

/// Construct the read-only probe command from an absolute path.
pub(super) fn process_reader_command(reader: &Path) -> io::Result<std::process::Command> {
    if !reader.is_absolute() {
        return Err(io::Error::other("process reader must be absolute"));
    }
    Ok(std::process::Command::new(reader))
}

#[cfg(target_os = "linux")]
/// Return the time left for the current process probe.
pub(super) fn remaining(deadline: Instant) -> io::Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .ok_or_else(|| io::ErrorKind::TimedOut.into())
}

/// Reuse the first persistent reader failure for the duration of this invocation.
#[cfg(target_os = "linux")]
pub(super) fn read_cached_hygiene_processes(
    reader: &Path,
    deadline: Instant,
    fault: &std::sync::OnceLock<String>,
) -> io::Result<HygieneInventory> {
    if let Some(error) = fault.get() {
        return Err(io::Error::other(error.clone()));
    }
    read_hygiene_processes(reader, deadline).inspect_err(|error| {
        if error.kind() != io::ErrorKind::TimedOut {
            let _ = fault.set(error.to_string());
        }
    })
}

/// Read a versioned hygiene inventory within the deadline.
#[cfg(target_os = "linux")]
pub fn read_hygiene_processes(reader: &Path, deadline: Instant) -> io::Result<HygieneInventory> {
    let output = crate::host_command::capture(
        process_reader_command(reader)?.arg("--hygiene-references"),
        remaining(deadline)?.min(Duration::from_secs(30)),
    )?;
    if !output.status.success() {
        return Err(hygiene_reader_exit(&output));
    }
    let rows = HygieneInventory::decode(&output.stdout).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "process reader incompatible: expected --hygiene-references version 1 ({error})"
            ),
        )
    })?;
    remaining(deadline)?;
    Ok(rows)
}

/// Name known helper failures without copying arbitrary stderr into the report.
#[cfg(target_os = "linux")]
fn hygiene_reader_exit(output: &std::process::Output) -> io::Error {
    let stderr = String::from_utf8_lossy(&output.stderr);
    if stderr.lines().any(|line| {
        line.starts_with("usage: pg-process-cwds ") && !line.contains("--hygiene-references")
    }) {
        return io::Error::new(
            io::ErrorKind::InvalidData,
            "process reader incompatible: --hygiene-references is unsupported",
        );
    }
    let errno = stderr.lines().find_map(|line| {
        let (_, suffix) = line
            .strip_prefix("process inventory: ")?
            .rsplit_once(" (os error ")?;
        suffix.strip_suffix(')')?.parse::<i32>().ok()
    });
    let reason = errno.map_or_else(
        || output.status.to_string(),
        |code| io::Error::from_raw_os_error(code).to_string(),
    );
    io::Error::other(format!(
        "process reader --hygiene-references failed: {reason}"
    ))
}
