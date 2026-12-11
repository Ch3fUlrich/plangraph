//! Bounded process evidence for disk hygiene.
use super::*;
use crate::disk_hygiene::{file_identity, invalid_inventory, HygieneInventory};
use crate::private_targets::{process_cargo_path, resolve_deleted_path};
use crate::proc_mounts::Mount;
use std::path::PathBuf;
use std::{
    collections::BTreeSet,
    ffi::OsStr,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    time::{Duration, Instant},
};

fn remaining(deadline: Instant) -> io::Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .ok_or_else(|| io::ErrorKind::TimedOut.into())
}

/// Obtain hygiene evidence from proc or the authoritative reader. If the reader fails,
/// preserve readable references and flag any resulting inventory as degraded.
pub fn hygiene_references(deadline: Instant) -> io::Result<HygieneInventory> {
    static READER_FAULT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    if reader_only() {
        return read_hygiene_processes(&process_reader(), deadline);
    }

    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    resolve_hygiene(
        scan_hygiene_processes(Path::new("/proc"), deadline),
        || read_cached_hygiene_processes(&process_reader(), deadline, &READER_FAULT),
        || scan_degraded_processes(Path::new("/proc"), deadline, uid),
    )
}

/// Try the authoritative reader before relying on incomplete process evidence.
pub(super) fn resolve_hygiene(
    direct: io::Result<HygieneInventory>,
    reader: impl FnOnce() -> io::Result<HygieneInventory>,
    degraded: impl FnOnce() -> io::Result<HygieneInventory>,
) -> io::Result<HygieneInventory> {
    resolve_processes(direct, || {
        reader().or_else(|fault| {
            let mut rows = degraded().map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!("process reader unavailable: {fault}; fallback: {error}"),
                )
            })?;
            rows.degraded = Some(format!(
                "process reader incompatible: {fault}; inventory may omit unreadable process references"
            ));
            Ok(rows)
        })
    })
}

/// Read the hygiene inventory in the privileged, read-only helper.
pub fn hygiene_references_direct() -> io::Result<HygieneInventory> {
    scan_hygiene_processes(Path::new("/proc"), Instant::now() + Duration::from_secs(30))
}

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

pub(super) fn read_hygiene_processes(
    reader: &Path,
    deadline: Instant,
) -> io::Result<HygieneInventory> {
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

fn start_time(pid: &Path) -> io::Result<Option<u64>> {
    let stat = match fs::read(pid.join("stat")) {
        Ok(stat) => stat,
        Err(error) if vanished(&error) => return Ok(None),
        Err(error) => return Err(error),
    };
    let field = stat.rsplit(|b| *b == b')').next().unwrap();
    std::str::from_utf8(field)
        .ok()
        .and_then(|rest| rest.split_ascii_whitespace().nth(19)?.parse().ok())
        .map(Some)
        .ok_or_else(invalid_inventory)
}

/// Mount tables (theirs, ours) of a process in another mount namespace than this one.
pub(super) type Foreign = (Vec<Mount>, Vec<Mount>);

fn foreign_mounts(pid: &Path) -> io::Result<Option<Foreign>> {
    let theirs = match fs::read_link(pid.join("ns/mnt")) {
        Ok(namespace) => namespace,
        Err(error) if vanished(&error) => return Ok(None),
        Err(error) => return Err(error),
    };
    if fs::read_link("/proc/self/ns/mnt")? == theirs {
        return Ok(None);
    }
    let ours = crate::proc_mounts::read(Path::new("/proc/self"))?;
    Ok(Some((crate::proc_mounts::read(pid)?, ours)))
}

fn insert_link(
    link: &Path,
    paths: &mut BTreeSet<Vec<u8>>,
    foreign: Option<&Foreign>,
) -> io::Result<()> {
    let name = match fs::read_link(link) {
        Ok(name) if name.is_absolute() => name,
        Ok(_) => return Ok(()),
        Err(error) if vanished(&error) => return Ok(()),
        Err(error) => return Err(error),
    };
    let meta = match fs::metadata(link) {
        Err(error) if !vanished(&error) => return Err(error),
        result => result.ok(),
    };
    paths.extend(place(&name, meta.as_ref(), foreign)?);
    Ok(())
}

/// The paths in this namespace that a process reference `name` (target metadata `meta`)
/// protects. A name from another mount namespace maps through both mount tables; an object
/// on a device this namespace does not mount is unreachable here and protects nothing.
pub(super) fn place(
    name: &Path,
    meta: Option<&fs::Metadata>,
    foreign: Option<&Foreign>,
) -> io::Result<Vec<Vec<u8>>> {
    let bytes = name.as_os_str().as_bytes();
    let deleted = bytes.strip_suffix(b" (deleted)");
    if deleted.is_some_and(|base| {
        base.starts_with(b"/memfd:") || base.starts_with(b"/SYSV") && !base[1..].contains(&b'/')
    }) {
        return Ok(vec![]);
    }
    let encode = |path: PathBuf| path.into_os_string().into_encoded_bytes();
    if let Some((theirs, ours)) = foreign {
        let base = deleted.map_or(name, |base| Path::new(OsStr::from_bytes(base)));
        let Some(actual) = meta else {
            return Ok(vec![]);
        };
        let Some(hosts) =
            crate::proc_mounts::host_paths(base, file_identity(actual).0, theirs, ours)
        else {
            return Ok(vec![]);
        };
        if hosts.is_empty() {
            return Err(invalid_inventory());
        }
        if deleted.is_some() {
            // A deleted inode may have no verifiable host name. Keep all possible former paths.
            return Ok(hosts.into_iter().map(encode).collect());
        }
        let mut verified = Vec::new();
        for host in hosts {
            if fs::metadata(&host).is_ok_and(|m| file_identity(&m) == file_identity(actual)) {
                verified.push(encode(fs::canonicalize(host)?));
            }
        }
        if verified.is_empty() {
            return Err(invalid_inventory());
        }
        return Ok(verified);
    }
    if let (Some(actual), Ok(named)) = (meta, fs::canonicalize(name)) {
        if file_identity(actual) == file_identity(&fs::metadata(&named)?) {
            return Ok(vec![encode(named)]);
        }
    }
    if let Some(base) = deleted {
        let base = Path::new(OsStr::from_bytes(base));
        let base = resolve_deleted_path(base, meta.map(file_identity))?;
        return Ok(vec![bytes.to_vec(), encode(base)]);
    } else if meta.is_some() {
        return Err(invalid_inventory());
    }
    Ok(vec![])
}

pub(super) fn scan_hygiene_processes(
    root: &Path,
    deadline: Instant,
) -> io::Result<HygieneInventory> {
    let mut rows = HygieneInventory::default();
    for pid in process_dirs(root)? {
        remaining(deadline)?;
        if let Some(row) = scan_pid(&pid?, deadline, None)? {
            rows.merge(row);
        }
    }
    remaining(deadline)?;
    Ok(rows)
}

enum ProcessAccess {
    OwnUser,
    Privileged,
    ForeignUser,
}

/// Determine how missing evidence from this process affects cleanup protections.
fn process_access(pid: &Path, uid: u32) -> io::Result<Option<ProcessAccess>> {
    let status = match fs::read_to_string(pid.join("status")) {
        Ok(status) => status,
        Err(error) if vanished(&error) => return Ok(None),
        Err(error)
            if error.kind() == io::ErrorKind::PermissionDenied
                && fs::metadata(pid).is_ok_and(|meta| meta.uid() == uid) =>
        {
            return Ok(Some(ProcessAccess::OwnUser));
        }
        Err(error) => return Err(error),
    };
    let uids = status
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))
        .and_then(|line| line.split_whitespace().map(|id| id.parse().ok()).collect())
        .filter(|uids: &Vec<u32>| !uids.is_empty());
    let uids = uids
        .filter(|uids| uids.len() == 4)
        .ok_or_else(invalid_inventory)?;
    if uids.contains(&uid) {
        return Ok(Some(ProcessAccess::OwnUser));
    }
    let permitted = status
        .lines()
        .find_map(|line| line.strip_prefix("CapPrm:"))
        .and_then(|mask| u64::from_str_radix(mask.trim(), 16).ok())
        .ok_or_else(invalid_inventory)?;
    let override_access = (1 << 1) | (1 << 2); // CAP_DAC_OVERRIDE and CAP_DAC_READ_SEARCH.
    let setuid = 1 << 7; // CAP_SETUID.
    Ok(Some(
        if uids.contains(&0) || permitted & (override_access | setuid) != 0 {
            ProcessAccess::Privileged
        } else {
            ProcessAccess::ForeignUser
        },
    ))
}

/// Retain readable foreign references, even when a later read of that PID is denied.
/// Count denied own-user rows so even owner-private paths retain their protection.
pub(super) fn scan_degraded_processes(
    root: &Path,
    deadline: Instant,
    uid: u32,
) -> io::Result<HygieneInventory> {
    let mut rows = HygieneInventory::default();
    for pid in process_dirs(root)? {
        remaining(deadline)?;
        if let Some(row) = scan_pid(&pid?, deadline, Some(uid))? {
            rows.merge(row);
        }
    }
    remaining(deadline)?;
    Ok(rows)
}

/// One process's cwd, open files, root, executable and Cargo target settings; `None` when
/// the process vanished or its pid was reused during the read.
fn scan_pid(
    pid: &Path,
    deadline: Instant,
    degraded_uid: Option<u32>,
) -> io::Result<Option<HygieneInventory>> {
    let mut row = HygieneInventory::default();
    let start = match start_time(pid) {
        Ok(Some(start)) => start,
        Ok(None) => return Ok(None),
        Err(error) => return partial_process(pid, degraded_uid, row, error),
    };
    let scanned = (|| {
        let foreign = foreign_mounts(pid)?;
        let foreign = foreign.as_ref();
        insert_link(&pid.join("cwd"), &mut row.cwds, foreign)?;
        for name in ["root", "exe"] {
            insert_link(&pid.join(name), &mut row.open_paths, foreign)?;
        }
        for fd in fs::read_dir(pid.join("fd"))? {
            remaining(deadline)?;
            match fd {
                Ok(fd) => insert_link(&fd.path(), &mut row.open_paths, foreign)?,
                Err(error) if vanished(&error) => continue,
                Err(error) => return Err(error),
            }
        }
        for field in fs::read(pid.join("environ"))?.split(|byte| *byte == 0) {
            remaining(deadline)?;
            if let Some(value) = field
                .strip_prefix(b"CARGO_TARGET_DIR=")
                .or_else(|| field.strip_prefix(b"CARGO_BUILD_TARGET_DIR="))
                .filter(|value| !value.is_empty())
            {
                row.cargo_targets.insert(
                    process_cargo_path(pid, Path::new(OsStr::from_bytes(value)))?
                        .into_os_string()
                        .into_encoded_bytes(),
                );
            }
        }
        Ok(())
    })();
    match (start_time(pid), scanned) {
        (Ok(time), _) if time != Some(start) => Ok(None),
        (_, Err(error)) | (Err(error), _) => partial_process(pid, degraded_uid, row, error),
        (Ok(_), Ok(())) => Ok(Some(row)),
    }
}

/// Keep any readable references when the fallback cannot inspect the whole process.
fn partial_process(
    pid: &Path,
    degraded_uid: Option<u32>,
    mut row: HygieneInventory,
    error: io::Error,
) -> io::Result<Option<HygieneInventory>> {
    let Some(uid) = degraded_uid.filter(|_| error.kind() == io::ErrorKind::PermissionDenied) else {
        return Err(error);
    };
    match process_access(pid, uid)? {
        Some(ProcessAccess::OwnUser) => {
            row.unreadable_own_processes = 1;
            Ok(Some(row))
        }
        Some(ProcessAccess::ForeignUser) => Ok(Some(row)),
        Some(ProcessAccess::Privileged) => Err(error),
        None => Ok(None),
    }
}
