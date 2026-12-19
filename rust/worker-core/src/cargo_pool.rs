//! Leased fixed-size pool of Cargo target directories with a per-slot size cap.
use crate::{
    cargo_cache::{try_exclusive_lease, ExclusiveLease},
    disk_hygiene::Report,
    run::record_io::atomic_write_private,
    sweep_runs,
};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub use crate::cargo_pool_telemetry::{
    check_queue_waits, count_cargo_lock_waits, host_name, observe_check_queue, record_check_queue,
    record_lock_wait, summarize_lock_waits, summarize_recent_lock_waits, CheckQueueHolder,
    CheckQueueWait, LockWaitSample, LockWaitSummary, LockWaitTracker,
};

#[path = "cargo_pool_command.rs"]
mod command;
pub use command::{busy_slots, configure_build_command, host_cores};

pub use crate::cargo_pool_trim::{enforce_pool_cap, enforce_review_slots};
use crate::cargo_pool_trim::{note_incomplete, pool_slot_size};

/// Above the measured size of one full-workspace debug test build (25.9 GB on the
/// busiest host); a host overrides it with `cargo-target-cap-gb` in its plangraph
/// config directory or `PLANGRAPH_CARGO_TARGET_CAP_GB`.
pub const DEFAULT_CARGO_TARGET_CAP_GB: u64 = 32;
/// After each run the post-run trim evicts stale build variants down to this share of the cap.
pub const WATERMARK_PERCENT: u64 = 75;
pub const DEFAULT_POOL_SLOTS: usize = 3;
const GIB: u64 = 1024 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SlotLeaseRecord {
    pub run_id: String,
    pub pid: u32,
    pub acquired_at: u64,
}

#[derive(Debug)]
pub struct SlotLease {
    pub primary: PathBuf,
    pub slot_index: usize,
    pub path: PathBuf,
    pub run_id: String,
    pub(crate) run_pool: Option<PathBuf>,
    /// The record of an exclusive lease; a shared lease of the primary writes none.
    lease_file: Option<PathBuf>,
    _flock: ExclusiveLease,
    _parent: Option<fs::File>,
    _temporary: Option<(tempfile::TempDir, fs::Metadata)>,
}

impl SlotLease {
    /// True when the slot is held exclusively, false for the shared lease of the primary.
    pub fn exclusive(&self) -> bool {
        self.lease_file.is_some()
    }
}

impl Drop for SlotLease {
    /// Release the lease and reclaim disposable output only when final protection checks pass.
    fn drop(&mut self) {
        if let Some(path) = &self.lease_file {
            let _ = fs::remove_file(path);
        }
        if let Some((target, original)) = self._temporary.take() {
            let path = target.keep();
            reclaim_temporary_check_target(&path, &original);
        }
    }
}

/// Keep a temporary target registered for hygiene after a busy or failed removal.
fn reclaim_temporary_check_target(path: &Path, original: &fs::Metadata) {
    let root = path.parent().expect("temporary target has a pool parent");
    let outcome = crate::cargo_pool_trim::remove_guarded_if(
        root,
        path,
        true,
        (None, None, "finished-fast-check-cargo-target"),
        |path| crate::cargo_pool_trim::original_target_is_idle(path, original),
    );
    match outcome {
        Ok(true) => (),
        Ok(false) => eprintln!(
            "fast-check target {} still in use or changed",
            path.display()
        ),
        Err(error) => eprintln!(
            "fast-check target {} cleanup failed: {error}",
            path.display()
        ),
    }
}

fn unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn parse_cap_gb(raw: &str) -> Option<u64> {
    raw.trim()
        .parse::<f64>()
        .ok()
        .filter(|gb| gb.is_finite() && *gb >= 0.0)
        .map(|gb| (gb * GIB as f64).round() as u64)
}

/// Host config file holding the cap in GB (one number), beside the `pgtest-required` marker.
pub fn cap_config_file() -> Option<PathBuf> {
    let root = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(root.join("plangraph").join("cargo-target-cap-gb"))
}

/// The environment wins, then the host config file, then the default; an unusable value falls through.
pub fn cap_bytes_from(env: Option<&str>, file: Option<&str>) -> u64 {
    env.and_then(parse_cap_gb)
        .or_else(|| file.and_then(parse_cap_gb))
        .unwrap_or(DEFAULT_CARGO_TARGET_CAP_GB * GIB)
}

pub fn configured_cap_bytes() -> u64 {
    let raw = std::env::var("PLANGRAPH_CARGO_TARGET_CAP_GB").ok();
    let file = cap_config_file().and_then(|path| fs::read_to_string(path).ok());
    cap_bytes_from(raw.as_deref(), file.as_deref())
}

/// Level the post-run trim leaves a target at: below the cap, so the next build starts with room.
pub fn watermark_bytes(cap_bytes: u64) -> u64 {
    cap_bytes / 100 * WATERMARK_PERCENT + cap_bytes % 100 * WATERMARK_PERCENT / 100
}

/// One slot per this many cores and per this much RAM: a build slot runs cargo with its own jobs.
pub const CORES_PER_SLOT: usize = 4;
pub const RAM_PER_SLOT_BYTES: u64 = 6 * GIB;
/// Lower bound of the resource rule: the primary, which the writers share, and one slot for
/// checks, so a check on a small host does not fall back to the primary.
pub const MIN_POOL_SLOTS: usize = 2;
/// Upper bound of the resource rule on a very large host.
pub const MAX_POOL_SLOTS: usize = 16;
/// The configured pool size (a host profile's `pool_slots`); wins over the resource rule.
pub const POOL_SLOTS_ENV: &str = "PLANGRAPH_POOL_SLOTS";

/// Slots the cores and RAM carry: `min(cores / 4, RAM / 6 GiB)` in `[MIN_POOL_SLOTS, MAX_POOL_SLOTS]`.
/// An unknown RAM leaves the cores alone to bound it; both unknown give `DEFAULT_POOL_SLOTS`.
pub fn resource_slot_limit(cores: Option<usize>, ram_bytes: Option<u64>) -> usize {
    let by_cores = cores.map(|c| c / CORES_PER_SLOT);
    let by_ram = ram_bytes.map(|r| (r / RAM_PER_SLOT_BYTES) as usize);
    let limit = match (by_cores, by_ram) {
        (Some(c), Some(r)) => c.min(r),
        (Some(n), None) | (None, Some(n)) => n,
        (None, None) => DEFAULT_POOL_SLOTS,
    };
    limit.clamp(MIN_POOL_SLOTS, MAX_POOL_SLOTS)
}

/// Read the host's total memory from the Linux memory counters.
fn total_ram_bytes(text: &str) -> Option<u64> {
    let kb = text
        .lines()
        .find_map(|line| line.strip_prefix("MemTotal:"))?;
    kb.split_whitespace()
        .next()?
        .parse::<u64>()
        .ok()?
        .checked_mul(1024)
}

/// The configured override or the resource limit from the host's cores and available RAM.
pub fn slot_limit() -> usize {
    let configured = std::env::var(POOL_SLOTS_ENV).ok();
    let cores = std::thread::available_parallelism().ok().map(|n| n.get());
    let meminfo = fs::read_to_string("/proc/meminfo").ok();
    slot_limit_for(configured.as_deref(), cores, meminfo.as_deref())
}

/// Resolve the explicit override and automatic hardware limit through the same policy.
fn slot_limit_for(configured: Option<&str>, cores: Option<usize>, meminfo: Option<&str>) -> usize {
    if let Some(n) = configured
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|n| (1..=MAX_POOL_SLOTS).contains(n))
    {
        return n;
    }
    let ram = meminfo.and_then(|text| {
        crate::host_probe::parse_meminfo(text)
            .ok()
            .map(|memory| memory.mem_available_mb.saturating_mul(1024 * 1024))
            .or_else(|| total_ram_bytes(text))
    });
    resource_slot_limit(cores, ram)
}

/// Number of pool slots that fit in free disk, clamped to `[1, default_slots]`.
pub fn slot_count(free_bytes: u64, measured_slot_bytes: u64, default_slots: usize) -> usize {
    let max_slots = default_slots.max(1);
    if measured_slot_bytes == 0 {
        return max_slots;
    }
    ((free_bytes / measured_slot_bytes) as usize).clamp(1, max_slots)
}

/// Pool size for `primary`: how many measured slots fit in the free disk beside it,
/// at most `slot_limit()` (cores and RAM). Keep an existing first check slot eligible for reuse.
pub fn configured_slot_count(primary: &Path) -> usize {
    let limit = slot_limit();
    let mut probe = primary;
    while !probe.exists() {
        match probe.parent() {
            Some(parent) => probe = parent,
            None => return limit,
        }
    }
    configured_slot_count_for(primary, crate::disk_runtime::disk_usage(probe).ok(), limit)
}

/// Count the slots using a snapshot of free bytes and the host's resource limit.
fn configured_slot_count_for(primary: &Path, free: Option<u64>, limit: usize) -> usize {
    let Some(free) = free else { return limit };
    let slots = existing_pool_slots(primary);
    let measured = slots
        .iter()
        .filter(|slot| !is_review_slot(slot))
        .map(|slot| pool_slot_size(slot).unwrap_or(0))
        .max()
        .unwrap_or(0);
    let count = slot_count(free, measured, limit);
    // The slot already uses disk space, so admitting a check can reuse its build products.
    if limit >= 2 && slots.iter().skip(1).any(|slot| slot.ends_with("slot-1")) {
        return count.max(2);
    }
    count
}

/// `primary` plus every `slot-*` directory currently present in its pool root. A pool that cannot
/// be listed counts as holding none: use `try_pool_slots` where the failure must be reported.
pub fn existing_pool_slots(primary: &Path) -> Vec<PathBuf> {
    try_pool_slots(primary).unwrap_or_else(|_| vec![primary.to_path_buf()])
}

/// As `existing_pool_slots`, with a missing pool root as an empty pool and every other
/// discovery failure as an error. The pool root and its slots must be real directories: a
/// symlinked `-pool` or `slot-*` is not ours to trim through (ancestors of the pool may be).
pub fn try_pool_slots(primary: &Path) -> io::Result<Vec<PathBuf>> {
    let mut slots = vec![primary.to_path_buf()];
    let root = pool_root(primary)?;
    match fs::symlink_metadata(&root) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(slots),
        Err(e) => return Err(e),
        Ok(meta) if !meta.is_dir() => {
            return Err(io::Error::other("pool root is not a real directory"))
        }
        Ok(_) => {}
    }
    let mut extra = Vec::new();
    for entry in fs::read_dir(&root)? {
        let entry = entry?;
        let named = entry
            .file_name()
            .to_str()
            .is_some_and(|n| n.starts_with("slot-") && !n.contains('.'));
        if named && entry.file_type()?.is_dir() {
            extra.push(entry.path());
        }
    }
    extra.sort();
    slots.extend(extra);
    Ok(slots)
}

/// Whether `slot` is a review seat's build slot, `slot-review-<id>`: one per seat run, so its
/// budget is fixed instead of counted per slot.
pub fn is_review_slot(slot: &Path) -> bool {
    slot.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with("slot-review-"))
}

/// The slots of the pool at `primary` as (ordinary ones with the primary first, review ones).
/// A pool that cannot be listed leaves the primary alone and is recorded as incomplete.
pub fn pool_slot_sets(primary: &Path, report: &mut Report) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let slots = try_pool_slots(primary).unwrap_or_else(|e| {
        let root = pool_root(primary).unwrap_or_else(|_| primary.to_path_buf());
        note_incomplete(report, &root, &e);
        vec![primary.to_path_buf()]
    });
    slots.into_iter().partition(|slot| !is_review_slot(slot))
}

/// Private and scratch discovery must leave every shared cache and its pool to the pool policy.
pub fn hygiene_exclusions(shared: &[PathBuf], home: &Path) -> Vec<PathBuf> {
    let fallback = shared
        .first()
        .and_then(|primary| crate::cargo_cache::review_fallback_primary(primary, home));
    let mut exclusions = Vec::new();
    for target in shared.iter().chain(fallback.iter()) {
        let canonical = target.canonicalize().unwrap_or_else(|_| target.clone());
        for primary in [target, &canonical] {
            if let Ok(pool) = crate::cargo_pool::pool_root(primary) {
                exclusions.push(pool.canonicalize().unwrap_or(pool));
            }
        }
        exclusions.push(canonical);
    }
    exclusions
}

#[cfg(target_os = "linux")]
pub(crate) fn hygiene_cap_failure(
    item: &crate::shared_target::Candidate,
    projected: &crate::disk_hygiene::Projection,
    room: impl Fn() -> bool,
) -> Option<&'static str> {
    let crate::shared_target::PoolCap(limit, total_limit, slots) = item.cap.as_ref()?;
    let mut total = 0u64;
    let mut complete = true;
    for slot in slots.iter().filter(|slot| slot.is_dir()) {
        if !room() {
            return Some("run_budget");
        }
        let remaining = total_limit.saturating_sub(total);
        let own_slot = slot.canonicalize().ok().as_ref() == Some(&item.scope);
        let threshold = if own_slot {
            remaining.min(*limit)
        } else {
            remaining
        };
        let projected = projected.under(slot);
        let mut size = 0u64;
        let measured = try_exclusive_lease(slot).ok().flatten().and_then(|_lease| {
            crate::disk_hygiene::scan_children_until(
                slot,
                &mut |bytes| {
                    size = size.saturating_add(bytes);
                    room() && size.saturating_sub(projected) <= threshold
                },
                crate::cargo_pool_trim::slot_entry,
            )
            .ok()
        });
        complete &= measured.is_some();
        let size = size.saturating_sub(projected);
        if size > threshold {
            return None;
        }
        total = total.saturating_add(size);
    }
    Some(if complete { "cap_met" } else { "run_budget" })
}

#[cfg(target_os = "linux")]
pub(crate) fn hygiene_variants(
    item: &crate::shared_target::Candidate,
    room: impl Fn() -> bool,
) -> Vec<crate::shared_target::Candidate> {
    let lease = room().then(|| item.lease().ok()).flatten();
    let Some(_lease) = lease else {
        return vec![];
    };
    let variants = crate::shared_target::candidates_until(&item.scope, SystemTime::now(), room)
        .unwrap_or_default();
    variants
        .into_iter()
        .enumerate()
        .filter_map(|(index, (path, _))| {
            if !path.starts_with(&item.path) {
                return None;
            }
            let identity = crate::disk_hygiene::file_identity(&path.symlink_metadata().ok()?);
            Some(crate::shared_target::Candidate {
                path,
                identity,
                variant: true,
                review_order: item.review_order.map(|_| index),
                ..item.clone()
            })
        })
        .collect()
}

/// Trim every idle slot of the pool at `primary` to `cap_bytes` each, ordinary slots together to
/// N x cap and review slots together to their fixed budget. Leased slots are skipped.
pub fn enforce_pool(
    primary: &Path,
    cap_bytes: u64,
    state: Option<&Path>,
    apply: bool,
    report: &mut Report,
) -> io::Result<u64> {
    crate::cargo_run_target::sweep_run_targets(primary, state, apply, report)?;
    let (ordinary, review) = pool_slot_sets(primary, report);
    let total = enforce_pool_cap(primary, &ordinary, cap_bytes, apply, report)?;
    Ok(total.saturating_add(enforce_review_slots(
        primary, &review, cap_bytes, apply, report,
    )?))
}

pub fn pool_root(primary: &Path) -> io::Result<PathBuf> {
    let parent = primary
        .parent()
        .ok_or_else(|| io::Error::other("primary cargo target requires a parent"))?;
    let name = primary
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| io::Error::other("primary cargo target requires a directory name"))?;
    Ok(parent.join(format!("{name}-pool")))
}

/// Ordered pool slot directories: slot 0 is `primary`; `1..count` live in `<primary>-pool/slot-<i>`.
pub fn pool_slots(primary: &Path, count: usize) -> io::Result<Vec<PathBuf>> {
    let n = count.max(1);
    let mut slots = Vec::with_capacity(n);
    slots.push(primary.to_path_buf());
    if n > 1 {
        let root = pool_root(primary)?;
        for idx in 1..n {
            slots.push(root.join(format!("slot-{idx}")));
        }
    }
    Ok(slots)
}

pub fn lease_file_path(slot: &Path) -> io::Result<PathBuf> {
    let name = slot
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| io::Error::other("slot requires a directory name"))?;
    Ok(slot.with_file_name(format!("{name}.lease.json")))
}

fn read_slot_record(path: &Path) -> Option<SlotLeaseRecord> {
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
}

/// The lease record of one slot of the pool at `primary`, and the slot's number (0 is the
/// primary). `None` when `slot` is not a slot of that pool or nobody holds it.
pub fn slot_lease(primary: &Path, slot: &Path) -> io::Result<Option<(usize, SlotLeaseRecord)>> {
    let logical_pool = pool_root(primary)?;
    let index = if slot == primary {
        0
    } else if slot.parent() == Some(logical_pool.as_path())
        || slot.parent()
            == Some(crate::cargo_build_target::native_directory(&logical_pool)?.as_path())
    {
        let name = slot.file_name().and_then(|n| n.to_str()).unwrap_or("");
        match name.strip_prefix("slot-").map(str::parse::<usize>) {
            Some(Ok(n)) if n > 0 && !name.contains('.') => n,
            // A run's own target (`run-<id>`) reports as slot 0 beside the primary.
            None if name.starts_with(crate::cargo_run_target::RUN_PREFIX)
                && !name.contains('.') =>
            {
                0
            }
            _ => return Ok(None),
        }
    } else if let Some(record) = read_slot_record(&lease_file_path(slot)?) {
        let pool = crate::cargo_build_target::native_directory(&logical_pool)?;
        let logical = crate::cargo_run_target::run_target_path(primary, &record.run_id)?;
        let alias = pool.join(logical.file_name().expect("run target name"));
        if alias.is_symlink() && crate::cargo_build_target::native_directory(&alias)? == slot {
            return Ok(Some((0, record)));
        }
        return Ok(None);
    } else {
        return Ok(None);
    };
    Ok(read_slot_record(&lease_file_path(slot)?).map(|record| (index, record)))
}

/// Read each pool slot's lease record in slot order, with missing or unreadable records as None.
pub fn slot_holders(
    primary: &Path,
    count: usize,
) -> io::Result<Vec<(usize, Option<SlotLeaseRecord>)>> {
    pool_slots(primary, count)?
        .into_iter()
        .enumerate()
        .map(|(i, slot)| Ok((i, read_slot_record(&lease_file_path(&slot)?))))
        .collect()
}

#[cfg(unix)]
fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    // SAFETY: kill(pid, 0) checks process existence without delivering a signal.
    if unsafe { libc::kill(pid as libc::pid_t, 0) } == 0 {
        return true;
    }
    io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

#[cfg(not(unix))]
fn pid_alive(_: u32) -> bool {
    false
}

pub(crate) fn run_terminal_or_missing(state: &Path, run_id: &str) -> bool {
    if run_id.is_empty() {
        return true;
    }
    let record_path = state.join("runs").join(run_id).join("record.json");
    let Ok(bytes) = fs::read(record_path) else {
        return true;
    };
    let Ok(row) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return true;
    };
    let Some(status) = row["status"].as_str() else {
        return true;
    };
    let survivors = match row.get("survivors") {
        None => false,
        Some(serde_json::Value::Array(pids)) => !pids.is_empty(),
        Some(_) => true,
    };
    sweep_runs::terminal(status) && !survivors
}

pub(crate) fn stale_reason(record: Option<&SlotLeaseRecord>, state: Option<&Path>) -> bool {
    let Some(rec) = record else {
        return true;
    };
    if !pid_alive(rec.pid) {
        return true;
    }
    state.is_some_and(|s| run_terminal_or_missing(s, &rec.run_id))
}

/// Remove un-flocked lease files whose owner pid is dead or whose run record is terminal.
pub fn reap_stale_leases(slots: &[PathBuf], state: Option<&Path>) -> io::Result<usize> {
    reap_stale_leases_with(slots, state, &|_| Ok(None))
}

fn reap_stale_leases_with(
    slots: &[PathBuf],
    state: Option<&Path>,
    directory: &impl Fn(&Path) -> io::Result<Option<fs::File>>,
) -> io::Result<usize> {
    let mut reaped = 0usize;
    for slot in slots {
        if !lease_file_path(slot)?.exists() {
            continue;
        }
        let parent = slot.parent().map(directory).transpose()?.flatten();
        let anchored = anchored_slot(parent.as_ref(), slot);
        let locked = anchored.as_deref().unwrap_or(slot);
        let lease_path = lease_file_path(locked)?;
        if !lease_path.exists() {
            continue;
        }
        let Some(_flock) = try_slot_lease(slot, anchored.as_deref())? else {
            continue;
        };
        let parsed = read_slot_record(&lease_path);
        if stale_reason(parsed.as_ref(), state) {
            match fs::remove_file(&lease_path) {
                Ok(()) => reaped += 1,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
    }
    Ok(reaped)
}

/// The lease of a run's own target `path`, whose cargo lock `flock` the caller already holds.
pub(crate) fn run_lease(
    primary: &Path,
    pool: Option<&Path>,
    path: &Path,
    run_id: &str,
    flock: ExclusiveLease,
) -> io::Result<SlotLease> {
    let lease_file = lease_file_path(path)?;
    let record = SlotLeaseRecord {
        run_id: run_id.to_owned(),
        pid: std::process::id(),
        acquired_at: unix_secs(),
    };
    atomic_write_private(
        &lease_file,
        &serde_json::to_vec(&record).map_err(io::Error::other)?,
    )?;
    Ok(SlotLease {
        primary: primary.to_path_buf(),
        slot_index: 0,
        path: path.to_path_buf(),
        run_id: run_id.to_owned(),
        run_pool: pool.map(Path::to_owned),
        lease_file: Some(lease_file),
        _flock: flock,
        _parent: None,
        _temporary: None,
    })
}

/// Lease a fresh check target in the pool without waiting on another build or copying a cache.
pub fn acquire_temporary_check_target(primary: &Path, run_id: &str) -> io::Result<SlotLease> {
    let root = pool_root(primary)?;
    fs::create_dir_all(&root)?;
    if !fs::symlink_metadata(&root)?.is_dir() {
        return Err(io::Error::other("pool root is not a real directory"));
    }
    let target = crate::run::record_io::private_temp_dir(&root, "run-fast-check-", "")?;
    let lock = try_exclusive_lease(target.path())?
        .ok_or_else(|| io::Error::other("fresh check target unexpectedly leased"))?;
    let mut lease = run_lease(primary, None, target.path(), run_id, lock)?;
    let original = target.path().symlink_metadata()?;
    lease._temporary = Some((target, original));
    Ok(lease)
}

/// Acquire an unused slot from `0..count`, reaping stale leases first.
pub fn acquire_slot(
    primary: &Path,
    count: usize,
    run_id: &str,
    state: Option<&Path>,
) -> io::Result<SlotLease> {
    acquire_slot_with(primary, count, run_id, state, |path| {
        fs::create_dir_all(path)?;
        Ok(None)
    })
}

pub fn acquire_slot_with(
    primary: &Path,
    count: usize,
    run_id: &str,
    state: Option<&Path>,
    directory: impl Fn(&Path) -> io::Result<Option<fs::File>>,
) -> io::Result<SlotLease> {
    let slots = pool_slots(primary, count)?;
    reap_stale_leases_with(&slots, state, &directory)?;
    lease_idle_slot(&slots, 0, run_id, &directory)?.ok_or_else(|| all_busy(slots.len()))
}

/// Lease an idle check slot; slot zero belongs to the writers, so a pool of one answers busy at once.
pub fn acquire_check_slot(
    primary: &Path,
    count: usize,
    run_id: &str,
    state: Option<&Path>,
) -> io::Result<SlotLease> {
    acquire_check_slot_with(primary, count, run_id, state, |path| {
        fs::create_dir_all(path)?;
        Ok(None)
    })
}

pub fn acquire_check_slot_with(
    primary: &Path,
    count: usize,
    run_id: &str,
    state: Option<&Path>,
    directory: impl Fn(&Path) -> io::Result<Option<fs::File>>,
) -> io::Result<SlotLease> {
    let slots = pool_slots(primary, count)?;
    reap_stale_leases_with(&slots[1..], state, &directory)?;
    lease_idle_slot(&slots, 1, run_id, &directory)?
        .ok_or_else(|| all_busy((slots.len() - 1).max(1)))
}

fn all_busy(count: usize) -> io::Error {
    io::Error::new(
        io::ErrorKind::WouldBlock,
        format!("all {count} cargo pool slots are busy"),
    )
}

#[cfg(target_os = "linux")]
fn anchored_slot(parent: Option<&fs::File>, slot: &Path) -> Option<PathBuf> {
    crate::disk_runtime::anchored_slot(parent, slot)
}

#[cfg(not(target_os = "linux"))]
fn anchored_slot(_: Option<&fs::File>, _: &Path) -> Option<PathBuf> {
    None
}

fn try_slot_lease(
    slot: &Path,
    #[allow(unused_variables)] anchored: Option<&Path>,
) -> io::Result<Option<ExclusiveLease>> {
    #[cfg(target_os = "linux")]
    if let Some(path) = anchored {
        return crate::cargo_cache::try_mounted_lease(path, true);
    }
    try_exclusive_lease(slot)
}

fn lease_idle_slot(
    slots: &[PathBuf],
    first: usize,
    run_id: &str,
    directory: &impl Fn(&Path) -> io::Result<Option<fs::File>>,
) -> io::Result<Option<SlotLease>> {
    for (slot_index, slot) in slots.iter().enumerate().skip(first) {
        let parent = slot.parent().map(&directory).transpose()?.flatten();
        let anchored = anchored_slot(parent.as_ref(), slot);
        let locked = anchored.as_deref().unwrap_or(slot);
        let Some(flock) = try_slot_lease(slot, anchored.as_deref())? else {
            continue;
        };
        directory(slot)?;
        let lease_file = lease_file_path(locked)?;
        let record = SlotLeaseRecord {
            run_id: run_id.to_owned(),
            pid: std::process::id(),
            acquired_at: unix_secs(),
        };
        let payload = serde_json::to_vec(&record).map_err(io::Error::other)?;
        atomic_write_private(&lease_file, &payload)?;
        return Ok(Some(SlotLease {
            primary: slots[0].clone(),
            slot_index,
            path: slot.clone(),
            run_id: run_id.to_owned(),
            run_pool: None,
            lease_file: Some(lease_file),
            _flock: flock,
            _parent: parent,
            _temporary: None,
        }));
    }
    Ok(None)
}

#[cfg(test)]
mod capacity_tests {
    use super::*;

    /// The configured pool applies free-memory pressure before any consumer enumerates its slots.
    #[test]
    fn one_slot_limit_uses_available_memory_and_preserves_the_override() {
        let meminfo =
            "MemTotal: 67108864 kB\nMemAvailable: 12582912 kB\nSwapTotal: 0 kB\nSwapFree: 0 kB\n";
        let primary = tempfile::tempdir().unwrap();
        let count = |setting| {
            configured_slot_count_for(
                primary.path(),
                None,
                slot_limit_for(setting, Some(32), Some(meminfo)),
            )
        };
        assert_eq!(count(None), 2);
        assert_eq!(count(Some("invalid")), 2);
        assert_eq!(count(Some(" 5 ")), 5);
    }

    #[test]
    fn legacy_run_targets_do_not_consume_slot_capacity() {
        let temp = tempfile::tempdir().unwrap();
        let primary = temp.path().join("cargo-target");
        let legacy = primary.join("run-12345678");
        fs::create_dir_all(&legacy).unwrap();
        fs::write(primary.join("artifact"), [0; 10]).unwrap();
        fs::write(legacy.join("private-artifact"), [0; 500]).unwrap();
        let run = crate::cargo_run_target::acquire_run_target(&primary, "run-modern", 0).unwrap();
        fs::write(run.path.join("private-artifact"), [0; 500]).unwrap();

        let count = configured_slot_count_for(&primary, Some(20), 8);
        assert_eq!(count, 2);
        let held = acquire_check_slot(&primary, count, "held-check", None).unwrap();
        assert_eq!(
            acquire_check_slot(&primary, count, "next-check", None)
                .unwrap_err()
                .kind(),
            io::ErrorKind::WouldBlock
        );
        let slot = held.path.clone();
        drop(held);

        let count = configured_slot_count_for(&primary, Some(5), 8);
        assert_eq!(count, 2, "admit checks to the slot that already exists");
        let next = acquire_check_slot(&primary, count, "next-check", None).unwrap();
        assert_eq!(next.path, slot);
        crate::cargo_run_target::reclaim_run_target(run).unwrap();
        assert!(legacy.exists(), "the wrapper owns its legacy target");
    }
}
