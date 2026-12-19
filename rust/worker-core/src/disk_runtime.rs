//! Disk sampling and shared rebuildable-cache cleanup for Linux worker hosts.
use crate::disk_hygiene::{Guards, Report};
use crate::run::record_io;
use std::{
    fs, io,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

#[path = "cargo_lock_holders.rs"]
mod cargo_lock_holders;

/// Atomically persist `disk-hygiene.json` and append a row to `disk-hygiene.ndjson`.
pub fn write_hygiene_report(state: &Path, report: &serde_json::Value) -> io::Result<Vec<u8>> {
    let mut report = report.clone();
    if report.get("ts").is_none_or(serde_json::Value::is_null) {
        report["ts"] = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_secs()
            .into();
    }
    let bytes = serde_json::to_vec(&report)?;
    record_io::atomic_write_private(&state.join("disk-hygiene.json"), &bytes)?;
    let mut line = bytes.clone();
    line.push(b'\n');
    record_io::append_private(&state.join("disk-hygiene.ndjson"), &line)?;
    Ok(bytes)
}

#[cfg(target_os = "linux")]
impl crate::disk_hygiene::HygieneReport {
    pub fn sync_timing(&mut self, budget: &crate::disk_hygiene::Budget<'_>) {
        self.time_to_first_removal = budget
            .first_removal
            .get()
            .map(|at| at.duration_since(budget.start).as_secs_f64());
        self.first_removal_deadline_missed &= self
            .time_to_first_removal
            .is_none_or(|elapsed| elapsed > budget.first_for.as_secs_f64());
    }

    pub fn sample_devices(&mut self, sample: impl Fn(&Path) -> io::Result<u64>) {
        let ids: Vec<_> = self.devices.keys().copied().collect();
        for device in ids {
            let now = UNIX_EPOCH.elapsed().unwrap_or_default();
            self.sample_end(device, sample(&self.devices[&device].root), now.as_secs());
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct DiskSpace {
    pub free: u64,
    pub total: u64,
}

impl DiskSpace {
    pub fn meets_floor(self, min_bytes: u64, min_percent: u8) -> bool {
        self.total > 0
            && self.free >= min_bytes
            && u128::from(self.free) * 100 >= u128::from(self.total) * u128::from(min_percent)
    }
}

pub fn disk_usage(path: &Path) -> io::Result<u64> {
    Ok(disk_space(path)?.free)
}

#[cfg(target_os = "linux")]
pub(crate) fn fd_path(dir: &fs::File) -> std::path::PathBuf {
    use std::os::fd::AsRawFd;
    std::path::PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()))
}

#[cfg(target_os = "linux")]
pub(crate) fn anchored_slot(parent: Option<&fs::File>, slot: &Path) -> Option<std::path::PathBuf> {
    parent.and_then(|fd| slot.file_name().map(|name| fd_path(fd).join(name)))
}

/// Create or open one real child directory of an already open directory.
#[cfg(unix)]
pub fn create_dir_at(parent: &fs::File, name: &std::ffi::OsStr) -> io::Result<fs::File> {
    use std::os::{
        fd::{AsRawFd, FromRawFd},
        unix::ffi::OsStrExt,
    };
    if Path::new(name).file_name() != Some(name) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected one directory component",
        ));
    }
    let c_name = std::ffi::CString::new(name.as_bytes())?;
    // SAFETY: c_name is a single terminated component and parent holds the directory open.
    if unsafe { libc::mkdirat(parent.as_raw_fd(), c_name.as_ptr(), 0o777) } != 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::AlreadyExists {
            return Err(error);
        }
    }
    // SAFETY: both arguments address live storage and an open directory descriptor.
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            c_name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat returned a new owned descriptor.
    Ok(unsafe { fs::File::from_raw_fd(fd) })
}

/// No subprocess (in particular no unbounded df invocation).
#[cfg(unix)]
pub fn disk_space(path: &Path) -> io::Result<DiskSpace> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: path is terminated and stat points to writable storage.
    if unsafe { libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: successful statvfs initialized stat.
    let stat = unsafe { stat.assume_init() };
    let bytes = |blocks| ((blocks as u128) * (stat.f_frsize as u128)).min(u64::MAX as u128) as u64;
    Ok(DiskSpace {
        free: bytes(stat.f_bavail),
        total: bytes(stat.f_blocks),
    })
}
#[cfg(windows)]
pub use crate::disk_runtime_windows::disk_space;

#[cfg(not(any(unix, windows)))]
pub fn disk_space(_: &Path) -> io::Result<DiskSpace> {
    Err(io::Error::other("disk hygiene requires a Unix host"))
}

/// Fail closed for every visible process, regardless of proc inode owner.
/// Non-dumpable processes can have root-owned proc inodes even for this user.
pub fn processes_direct() -> io::Result<(Vec<std::path::PathBuf>, bool)> {
    scan_process_paths(Path::new("/proc"), false)
}
/// Includes files and executables even when a process has changed its working directory.
pub fn process_references_direct() -> io::Result<(Vec<std::path::PathBuf>, bool)> {
    scan_process_paths(Path::new("/proc"), true)
}

/// Process names that mark a running build.
const BUILD_TOOLS: [&str; 11] = [
    "cargo", "rustc", "rustdoc", "cc", "gcc", "clang", "ld", "npm", "make", "cmake", "ninja",
];

fn scan_process_paths(
    root: &Path,
    references: bool,
) -> io::Result<(Vec<std::path::PathBuf>, bool)> {
    let mut cwds = Vec::new();
    let mut building = false;
    for path in process_dirs(root)? {
        let path = path?;
        match fs::read_to_string(path.join("comm")) {
            Ok(name) => building |= BUILD_TOOLS.contains(&name.trim()),
            Err(e) if !vanished(&e) => return Err(e),
            _ => {}
        }
        push_process_path(&path.join("cwd"), &mut cwds)?;
        if references {
            push_process_path(&path.join("exe"), &mut cwds)?;
            push_process_path(&path.join("root"), &mut cwds)?;
            match fs::read_dir(path.join("fd")) {
                Ok(fds) => {
                    for fd in fds {
                        match fd {
                            Ok(fd) => push_process_path(&fd.path(), &mut cwds)?,
                            Err(e) if !vanished(&e) => return Err(e),
                            Err(_) => {}
                        }
                    }
                }
                Err(e) if !vanished(&e) => return Err(e),
                Err(_) => {}
            }
        }
    }
    Ok((cwds, building))
}

fn process_dirs(root: &Path) -> io::Result<impl Iterator<Item = io::Result<std::path::PathBuf>>> {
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

fn push_process_path(path: &Path, output: &mut Vec<std::path::PathBuf>) -> io::Result<()> {
    match fs::read_link(path) {
        Ok(target) if target.is_absolute() => output.push(target),
        Err(e) if !vanished(&e) => return Err(e),
        _ => {}
    }
    Ok(())
}

/// `PG_PROCESS_INVENTORY=reader` takes the inventory from the process reader alone, never from `/proc`:
/// fixtures that must not see the host's own builds set it; the default is the scan with the reader as
/// its fallback when `/proc` entries are unreadable.
fn reader_only() -> bool {
    std::env::var_os("PG_PROCESS_INVENTORY").is_some_and(|value| value == "reader")
}

pub fn processes() -> io::Result<(Vec<std::path::PathBuf>, bool)> {
    if reader_only() {
        return read_processes(&[]);
    }
    resolve_processes(processes_direct(), || read_processes(&[]))
}

pub fn process_references() -> io::Result<(Vec<std::path::PathBuf>, bool)> {
    if reader_only() {
        return read_processes(&["--references"]);
    }
    resolve_processes(process_references_direct(), || {
        read_processes(&["--references"])
    })
}

fn read_processes(args: &[&str]) -> io::Result<(Vec<std::path::PathBuf>, bool)> {
    let bytes = process_reader_output(&process_reader(), args, std::time::Duration::from_secs(30))?;
    let rows: (Vec<std::path::PathBuf>, bool) =
        serde_json::from_slice(&bytes).map_err(io::Error::other)?;
    if rows.0.iter().any(|p| !p.is_absolute()) {
        return Err(io::Error::other("invalid process path"));
    }
    Ok(rows)
}

fn process_reader() -> std::path::PathBuf {
    std::env::var_os("PG_PROCESS_CWD_READER")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| "/usr/local/libexec/pg-process-cwds".into())
}

fn process_reader_output(
    reader: &Path,
    args: &[&str],
    timeout: std::time::Duration,
) -> io::Result<Vec<u8>> {
    crate::host_command::output(process_reader_command(reader)?.args(args), timeout)
}

/// Construct the read-only probe command from an absolute path.
fn process_reader_command(reader: &Path) -> io::Result<std::process::Command> {
    if !reader.is_absolute() {
        return Err(io::Error::other("process reader must be absolute"));
    }
    Ok(std::process::Command::new(reader))
}

#[cfg(target_os = "linux")]
pub use hygiene::{hygiene_references, hygiene_references_direct};

#[cfg(target_os = "linux")]
#[path = "disk_runtime_inventory.rs"]
mod hygiene;

fn vanished(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotFound || error.raw_os_error() == Some(libc::ESRCH)
}
pub fn shared_cache(
    path: &Path,
    guards: &Guards,
    building: bool,
    apply: bool,
    report: &mut Report,
) -> io::Result<()> {
    shared_cache_capped(path, guards, building, 0, true, apply, report)
}

/// Best-effort cap enforcement after a train check or writer has released its build lease.
pub fn post_run_cargo(
    checkout: &Path,
    pin: &crate::cargo_build_target::Placement,
) -> io::Result<Report> {
    reclaim_admitted_target(
        checkout,
        pin,
        crate::cargo_pool::configured_cap_bytes(),
        false,
    )
}

/// Reclaim the pinned target, optionally restricting all eviction to identified Cargo output.
fn reclaim_admitted_target(
    checkout: &Path,
    pin: &crate::cargo_build_target::Placement,
    cap: u64,
    require_cargo_output: bool,
) -> io::Result<Report> {
    #[cfg(target_os = "linux")]
    let _mount = crate::cargo_cache::BuildMount::open(pin)?;
    #[cfg(not(target_os = "linux"))]
    pin.revalidate()?;
    post_run_cargo_using(
        checkout,
        &pin.primary,
        cap,
        require_cargo_output,
        process_references,
    )
}

/// Bring the admitted target below the push cap in the host namespace before invoking Git.
pub fn pre_push_cargo(
    checkout: &Path,
    pin: &crate::cargo_build_target::Placement,
) -> io::Result<()> {
    pre_push_cargo_with_cap(checkout, pin, crate::cargo_pool::configured_cap_bytes())
}

/// Check the admitted slot against the given cap, reclaiming shared output if needed.
fn pre_push_cargo_with_cap(
    checkout: &Path,
    pin: &crate::cargo_build_target::Placement,
    cap: u64,
) -> io::Result<()> {
    pin.revalidate()?;
    let target = &pin.primary;
    let measure = || crate::cargo_pool_trim::pool_slot_size(target);
    if measure()? < cap {
        return Ok(());
    }
    let report = reclaim_admitted_target(checkout, pin, cap, true)?;
    let bytes = measure()?;
    if bytes < cap {
        return Ok(());
    }
    Err(io::Error::other(format!(
        "cargo_target_cap: {} has {bytes} bytes (cap {cap}); {}",
        target.display(),
        if report.skipped.is_empty() {
            "no eligible Cargo output remains to reclaim".to_owned()
        } else {
            report.skipped.join("; ")
        }
    )))
}

fn post_run_cargo_using(
    checkout: &Path,
    target: &Path,
    cap: u64,
    require_cargo_output: bool,
    processes: impl FnMut() -> io::Result<(Vec<std::path::PathBuf>, bool)>,
) -> io::Result<Report> {
    if crate::cleanup_policy::Policy::load()?.protects_repo(checkout)? {
        let mut report = Report::default();
        report
            .skipped
            .push(format!("{} (protected project)", checkout.display()));
        return Ok(report);
    }
    let guards = Guards {
        pinned: vec![checkout.canonicalize()?],
        live: vec![],
    };
    let mut report = Report::default();
    shared_cache_levels(
        target,
        &guards,
        false,
        (crate::cargo_pool::watermark_bytes(cap), cap),
        require_cargo_output,
        false,
        true,
        &mut report,
        processes,
    )?;
    Ok(report)
}
/// Above the cap, reclaim oldest idle candidates even without disk pressure.
#[allow(clippy::too_many_arguments)]
pub fn shared_cache_capped(
    path: &Path,
    guards: &Guards,
    building: bool,
    cap: u64,
    pressure: bool,
    apply: bool,
    report: &mut Report,
) -> io::Result<()> {
    shared_cache_using(
        path, guards, building, cap, pressure, apply, report, processes,
    )
}
#[allow(clippy::too_many_arguments)]
fn shared_cache_using(
    path: &Path,
    guards: &Guards,
    building: bool,
    cap: u64,
    pressure: bool,
    apply: bool,
    report: &mut Report,
    process_reader: impl FnMut() -> io::Result<(Vec<std::path::PathBuf>, bool)>,
) -> io::Result<()> {
    shared_cache_levels(
        path,
        guards,
        building,
        (cap, cap),
        false,
        pressure,
        apply,
        report,
        process_reader,
    )
}

/// `levels` = (stale build variants go until the target is under .0, whole debug profiles only above .1).
#[allow(clippy::too_many_arguments)]
fn shared_cache_levels(
    path: &Path,
    guards: &Guards,
    building: bool,
    (variant_cap, cap): (u64, u64),
    require_cargo_output: bool,
    pressure: bool,
    apply: bool,
    report: &mut Report,
    mut process_reader: impl FnMut() -> io::Result<(Vec<std::path::PathBuf>, bool)>,
) -> io::Result<()> {
    if building {
        return Ok(());
    }
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err(io::Error::other("unsafe shared cache"));
    }
    #[cfg(unix)]
    if !crate::private_targets::owned(path)? {
        return Err(io::Error::other("shared cache has a different owner"));
    }
    let canonical = path.canonicalize()?;
    if guards.protects(path) || guards.protects(&canonical) {
        return Ok(());
    }
    // Hold the sibling lease through every scan, process probe and deletion.
    // See the cross-language contract in spawner-disk-admission.md.
    let Some(_lease) = crate::cargo_cache::try_exclusive_lease(path)? else {
        let reason = if require_cargo_output {
            cargo_lock_holders::preflight_refusal(path)
        } else {
            "cache lease held".to_owned()
        };
        report.skipped.push(format!("{}: {reason}", path.display()));
        return Ok(());
    };
    match fs::symlink_metadata(canonical.join(".git")) {
        Ok(_) => {
            report
                .skipped
                .push(format!("{}: contains .git", canonical.display()));
            return Ok(());
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    if require_cargo_output && !crate::shared_target::cargo_output(&canonical) {
        report.skipped.push(format!(
            "{}: not an identified Cargo target",
            canonical.display()
        ));
        return Ok(());
    }
    let (cwds, building) = process_reader()?;
    if building || cwds.iter().any(|p| p.starts_with(&canonical)) {
        report.skipped.push(format!(
            "{}: active build or process reference",
            canonical.display()
        ));
        return Ok(());
    }
    // Sizes, candidates and removals all use the canonical path, the key of the dry-run projection.
    let mut bytes = match crate::cargo_pool_trim::pool_slot_size(&canonical) {
        Ok(bytes) if !apply => bytes.saturating_sub(report.projected.under(&canonical)),
        Ok(bytes) => bytes,
        Err(e) => {
            crate::cargo_pool_trim::note_incomplete(report, &canonical, &e);
            return Ok(());
        }
    };
    let candidates =
        match crate::shared_target::candidates(&canonical, std::time::SystemTime::now()) {
            Ok(candidates) => candidates,
            Err(e) => {
                crate::cargo_pool_trim::note_incomplete(report, &canonical, &e);
                return Ok(());
            }
        };
    for (candidate, size) in candidates {
        if !pressure && bytes <= variant_cap {
            break;
        }
        if guards.protects(&candidate) || (!apply && report.projected.covers(&candidate)) {
            continue;
        }
        // Recheck eligibility before the final process probe, so a potentially
        // expensive filesystem scan never separates that probe from removal.
        if apply
            && !crate::shared_target::candidates(&canonical, std::time::SystemTime::now())?
                .iter()
                .any(|(p, _)| p == &candidate)
        {
            continue;
        }
        let (cwds, building) = process_reader()?;
        if building || cwds.iter().any(|p| p.starts_with(&canonical)) {
            return Ok(());
        }
        if let Some(credit) = remove_cache_entry(&canonical, &candidate, size, apply, report) {
            bytes = bytes.saturating_sub(credit);
        }
    }
    if bytes > cap {
        let profiles = match crate::shared_target::debug_profiles(&canonical) {
            Ok(profiles) => profiles,
            Err(e) => {
                crate::cargo_pool_trim::note_incomplete(report, &canonical, &e);
                return Ok(());
            }
        };
        for (profile, size) in profiles {
            if bytes <= cap {
                break;
            }
            if guards.protects(&profile) || (!apply && report.projected.covers(&profile)) {
                continue;
            }
            let (cwds, building) = process_reader()?;
            if building || cwds.iter().any(|p| p.starts_with(&canonical)) {
                return Ok(());
            }
            if let Some(credit) = remove_cache_entry(&canonical, &profile, size, apply, report) {
                bytes = bytes.saturating_sub(credit);
            }
        }
    }
    Ok(())
}

/// One removal of the shared cache, per unit or per whole profile, through the shared guard
/// (the cache lease is held): a refusal is a skip in a dry run as in a real one. Returns the
/// bytes credited.
fn remove_cache_entry(
    cache: &Path,
    entry: &Path,
    size: u64,
    apply: bool,
    report: &mut Report,
) -> Option<u64> {
    if let Err(e) = crate::cargo_pool_trim::remove_guarded(cache, entry, apply) {
        report.skipped.push(format!("{} ({e})", entry.display()));
        return None;
    }
    let credit = if apply {
        report.freed_bytes = report.freed_bytes.saturating_add(size);
        size
    } else {
        report.projected.project(entry, size)
    };
    report.actions.push(format!(
        "{} {} bytes={size}",
        if apply { "removed" } else { "would-remove" },
        entry.display()
    ));
    Some(credit)
}

fn resolve_processes<T>(
    direct: io::Result<T>,
    reader: impl FnOnce() -> io::Result<T>,
) -> io::Result<T> {
    match direct {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => reader(),
        other => other,
    }
}
#[cfg(all(test, target_os = "linux"))]
#[path = "disk_runtime_fallback_tests.rs"]
mod fallback_tests;
#[cfg(test)]
#[path = "disk_runtime_tests.rs"]
mod tests;
