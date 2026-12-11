use super::Result;
use pg_worker_core::cargo_build_target::{self, Placement};
use pg_worker_core::cargo_pool;
use pg_worker_core::cargo_pool::{LockWaitSample, LockWaitTracker};
#[cfg(all(test, unix))]
use pg_worker_core::executable_test_support;
use pg_worker_core::stall::spawn_retrying;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub(super) const POOL_BUSY: &str = "cargo pool busy";
const SLOT_WAIT_ERROR: &str = "PG_FAST_CHECK_SLOT_WAIT_S must be whole seconds from 0 to 7200";
const SLOT_RETRY_INTERVAL: Duration = Duration::from_millis(200);

#[cfg(target_os = "linux")]
#[test]
fn build_target_refusal_precedes_slot_acquisition() {
    const ROOT: &str = "PG_TEST_FAST_CHECK_BUILD_REFUSAL";
    if let Some(root) = std::env::var_os(ROOT) {
        let root = PathBuf::from(root);
        let expected = format!(
            "disk_low: no work mount meets 5 GiB and 10% free ({}: work mount unavailable)",
            root.join("missing").display()
        );
        assert_eq!(super::owned::run(&root, &[]).unwrap_err(), expected);
        assert!(!root.join("cache").exists() && !root.join("missing").exists());
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "fast_checks::target::build_target_refusal_precedes_slot_acquisition",
        ])
        .env(ROOT, temp.path())
        .env("PLANGRAPH_BUILD_MOUNTS", temp.path().join("missing"))
        .env_remove("PLANGRAPH_DISK_MIN_FREE_PERCENT")
        .env_remove("PLANGRAPH_ADMITTED_CARGO_TARGET")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

pub(super) fn resolve_placement() -> Result<Placement> {
    cargo_build_target::resolve_child().map_err(|error| error.to_string())
}
#[cfg(target_os = "linux")]
pub(super) type MountGuard = Option<pg_worker_core::cargo_cache::BuildMount>;
#[cfg(not(target_os = "linux"))]
pub(super) type MountGuard = Option<()>;

pub(super) fn jail_binary(target: &Path) -> PathBuf {
    target
        .join("debug")
        .join(format!("pg-jail{}", std::env::consts::EXE_SUFFIX))
}

fn state_dir() -> Option<PathBuf> {
    std::env::var_os("PLANGRAPH_STATE_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state/plangraph"))
        })
}

/// What a cargo step records about the slot it builds in.
pub(super) trait SlotRef {
    fn run_id(&self) -> &str;
    fn slot_index(&self) -> usize;
}

impl SlotRef for cargo_pool::SlotLease {
    fn run_id(&self) -> &str {
        &self.run_id
    }
    fn slot_index(&self) -> usize {
        self.slot_index
    }
}

/// The slot an owned-worktree check names for its child.
pub(super) const LEASED_SLOT_ENV: &str = "PG_FAST_CHECK_LEASED_SLOT";

/// The cargo target a check builds in: leased by this process, or leased by the parent that
/// runs this check inside the slot's persistent checkout.
#[derive(Debug)]
pub(super) struct Held {
    pub path: PathBuf,
    slot_index: usize,
    run_id: String,
    _lease: Option<cargo_pool::SlotLease>,
}

impl SlotRef for Held {
    fn run_id(&self) -> &str {
        &self.run_id
    }
    fn slot_index(&self) -> usize {
        self.slot_index
    }
}

impl Held {
    pub(super) fn leased(lease: cargo_pool::SlotLease) -> Self {
        Self {
            path: lease.path.clone(),
            slot_index: lease.slot_index,
            run_id: lease.run_id.clone(),
            _lease: Some(lease),
        }
    }

    /// An owned check can use CARGO_TARGET_DIR when its direct supervisor holds that slot.
    pub(super) fn from_supervisor(primary: &Path) -> Result<Option<Self>> {
        #[cfg(unix)]
        if let Some(named) = std::env::var_os("CARGO_TARGET_DIR") {
            let parent = std::os::unix::process::parent_id();
            if let Ok(held) = Self::inherited_from(primary, Path::new(&named), parent) {
                die_with_parent(parent)?;
                return Ok(Some(held));
            }
        }
        #[cfg(not(unix))]
        let _ = primary;
        Ok(None)
    }

    /// Borrow a slot from the parent or from the supervisor of an owned-worktree check.
    pub(super) fn inherited(primary: &Path, named: &Path) -> Result<Self> {
        #[cfg(unix)]
        {
            let parent = std::os::unix::process::parent_id();
            let held = Self::inherited_from(primary, named, parent).or_else(|error| {
                if let Some(supervisor) = super::owned::supervisor_of_owning_check(parent) {
                    return Self::inherited_from(primary, named, supervisor);
                }
                Err(error)
            })?;
            die_with_parent(parent)?;
            Ok(held)
        }
        #[cfg(not(unix))]
        Err(format!("{LEASED_SLOT_ENV} needs a unix host"))
    }

    fn inherited_from(primary: &Path, named: &Path, parent: u32) -> Result<Self> {
        let held = cargo_pool::slot_lease(primary, named).map_err(|e| e.to_string())?;
        let Some((slot_index, record)) = held else {
            return Err(format!("{LEASED_SLOT_ENV} names no leased slot"));
        };
        if record.pid != parent {
            return Err(format!(
                "{LEASED_SLOT_ENV} slot is not held by the parent process"
            ));
        }
        if pg_worker_core::cargo_cache::try_shared_lease(named)
            .map_err(|error| error.to_string())?
            .is_some()
        {
            return Err(format!("{LEASED_SLOT_ENV} slot has no exclusive lease"));
        }
        Ok(Self {
            path: named.to_path_buf(),
            slot_index,
            run_id: record.run_id,
            _lease: None,
        })
    }
}

/// The child holds no lock of its own, so neither it nor the cargo processes below it may outlive
/// the parent that does: once the parent dies another run may reap the lease and rewrite the
/// slot's checkout. The child leads its own process group and a watcher thread kills that whole
/// group when the parent is gone, which reaches grandchildren that a parent-death signal on the
/// child alone would leave running.
#[cfg(target_os = "linux")]
fn die_with_parent(parent: u32) -> Result<()> {
    if std::os::unix::process::parent_id() != parent {
        return Err("the process holding the slot exited".into());
    }
    // SAFETY: setpgid(0, 0) only moves this process into a new group of its own.
    if unsafe { libc::setpgid(0, 0) } != 0 {
        return Err("cannot tie the check to its parent process".into());
    }
    std::thread::Builder::new()
        .name("slot-parent-watch".into())
        .spawn(move || {
            while std::os::unix::process::parent_id() == parent {
                std::thread::sleep(Duration::from_millis(50));
            }
            // SAFETY: SIGKILL to this process's own group; the group was created above.
            unsafe { libc::killpg(libc::getpgrp(), libc::SIGKILL) };
        })
        .map_err(|_| "cannot tie the check to its parent process".to_string())?;
    Ok(())
}

#[cfg(all(unix, not(target_os = "linux")))]
fn die_with_parent(_: u32) -> Result<()> {
    Ok(())
}

/// Run one step, echo its stderr unchanged, and for cargo steps record how long it
/// waited on Cargo file locks (real milliseconds) in the per-host telemetry log.
pub(super) fn run_step(
    command: &mut Command,
    program: &str,
    lease: &impl SlotRef,
) -> std::io::Result<std::process::ExitStatus> {
    run_step_with_state(command, program, lease, state_dir().as_deref())
}

fn run_step_with_state(
    command: &mut Command,
    program: &str,
    lease: &impl SlotRef,
    state: Option<&Path>,
) -> std::io::Result<std::process::ExitStatus> {
    if Path::new(program).file_name().and_then(|n| n.to_str()) != Some("cargo") {
        return spawn_retrying(command)?.wait();
    }
    let tests = is_cargo_test(command);
    if tests {
        if let Some(singles) = split_packages(command) {
            for mut single in singles {
                let status = run_step_with_state(&mut single, program, lease, state)?;
                if !status.success() {
                    return Ok(status);
                }
            }
            return Ok(zero_exit_status());
        }
    }
    if tests {
        command.stdout(Stdio::piped());
    }
    let started = Instant::now();
    let mut child = spawn_retrying(command.stderr(Stdio::piped()))?;
    let stdout = child
        .stdout
        .take()
        .map(|stdout| std::thread::spawn(move || observe_tests(std::io::BufReader::new(stdout))));
    let stderr = child.stderr.take().expect("piped stderr");
    let reader = std::thread::spawn(move || {
        observe_stderr(std::io::BufReader::new(stderr), || {
            started.elapsed().as_millis() as u64
        })
    });
    let status = child.wait()?;
    let build_ms = (started.elapsed().as_millis() as u64).max(1);
    let (blocking_events, lock_wait_ms) = reader
        .join()
        .map(|t| t.finish(build_ms))
        .unwrap_or_default();
    if let Some(state) = state {
        let _ = cargo_pool::record_lock_wait(
            state,
            &LockWaitSample {
                host: cargo_pool::host_name(),
                run_id: lease.run_id().to_owned(),
                slot: lease.slot_index(),
                build_ms,
                lock_wait_ms,
                blocking_events,
                ts: SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs()),
            },
        );
    }
    let positive_tests = stdout.is_some_and(|reader| reader.join().unwrap_or(false));
    if tests && status.success() && !positive_tests {
        eprintln!("fast-checks: Cargo test step reported no passing tests");
        return Ok(zero_test_status());
    }
    Ok(status)
}

/// Cargo options that take a separate value and may precede the verb.
const VALUE_FLAGS: [&str; 6] = [
    "-C",
    "--config",
    "-Z",
    "--color",
    "--manifest-path",
    "--target-dir",
];

/// The cargo verb: the first argument that is neither a flag (with its value) nor a `+toolchain`.
fn cargo_verb<'a>(args: &[&'a std::ffi::OsStr]) -> Option<&'a std::ffi::OsStr> {
    let mut args = args.iter().copied();
    while let Some(arg) = args.next() {
        let text = arg.to_str().unwrap_or("");
        if VALUE_FLAGS.contains(&text) {
            args.next();
        } else if !text.starts_with('-') && !text.starts_with('+') {
            return Some(arg);
        }
    }
    None
}

fn is_cargo_test(command: &Command) -> bool {
    let args: Vec<_> = command.get_args().collect();
    cargo_verb(&args).is_some_and(|verb| verb == "test")
        || args
            .windows(3)
            .any(|words| words == ["--", "cargo", "test"])
}

/// One command per selected package when a cargo test names several, so a package without any test
/// cannot hide behind a sibling that ran tests. Packages after `--` belong to another program.
fn split_packages(command: &Command) -> Option<Vec<Command>> {
    let args: Vec<String> = command
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let end = args
        .iter()
        .position(|arg| arg == "--")
        .unwrap_or(args.len());
    let mut packages = Vec::new();
    let mut slots = Vec::new();
    let mut index = 0;
    while index < end {
        let arg = args[index].as_str();
        let (name, width) = match arg {
            "-p" | "--package" => (args.get(index + 1).cloned(), 2),
            _ => match arg.strip_prefix("--package=") {
                Some(name) => (Some(name.to_owned()), 1),
                None => (None, 1),
            },
        };
        if let Some(name) = name {
            packages.push(name);
            slots.push((index, width));
        }
        index += width;
    }
    if packages.len() < 2 {
        return None;
    }
    Some(
        packages
            .iter()
            .map(|package| {
                let mut single = Command::new(command.get_program());
                let mut skip = 0;
                for (i, arg) in args.iter().enumerate() {
                    if skip > 0 {
                        skip -= 1;
                        continue;
                    }
                    match slots.iter().find(|(at, _)| *at == i) {
                        Some((at, width)) if *at == slots[0].0 => {
                            single.args(["-p", package]);
                            skip = width - 1;
                        }
                        Some((_, width)) => skip = width - 1,
                        None => {
                            single.arg(arg);
                        }
                    }
                }
                for (key, value) in command.get_envs() {
                    match value {
                        Some(value) => single.env(key, value),
                        None => single.env_remove(key),
                    };
                }
                if let Some(dir) = command.get_current_dir() {
                    single.current_dir(dir);
                }
                single
            })
            .collect(),
    )
}

fn observe_tests(mut reader: impl BufRead) -> bool {
    let mut positive = false;
    let mut line = Vec::new();
    while reader.read_until(b'\n', &mut line).unwrap_or(0) > 0 {
        let _ = std::io::stdout().write_all(&line);
        if let Some(summary) = String::from_utf8_lossy(&line).strip_prefix("test result: ok. ") {
            let mut fields = summary.split_whitespace();
            positive |= fields
                .next()
                .is_some_and(|count| count.parse::<u64>().is_ok_and(|n| n > 0))
                && fields.next() == Some("passed;");
        }
        line.clear();
    }
    positive
}

#[cfg(unix)]
fn zero_exit_status() -> std::process::ExitStatus {
    use std::os::unix::process::ExitStatusExt;
    std::process::ExitStatus::from_raw(0)
}

#[cfg(windows)]
fn zero_exit_status() -> std::process::ExitStatus {
    use std::os::windows::process::ExitStatusExt;
    std::process::ExitStatus::from_raw(0)
}

#[cfg(unix)]
fn zero_test_status() -> std::process::ExitStatus {
    use std::os::unix::process::ExitStatusExt;
    std::process::ExitStatus::from_raw(1 << 8)
}

#[cfg(windows)]
fn zero_test_status() -> std::process::ExitStatus {
    use std::os::windows::process::ExitStatusExt;
    std::process::ExitStatus::from_raw(1)
}

fn observe_stderr(mut reader: impl BufRead, mut now_ms: impl FnMut() -> u64) -> LockWaitTracker {
    let mut tracker = LockWaitTracker::default();
    let mut line = Vec::new();
    while reader.read_until(b'\n', &mut line).unwrap_or(0) > 0 {
        let _ = std::io::stderr().write_all(&line);
        tracker.observe(&String::from_utf8_lossy(&line), now_ms());
        line.clear();
    }
    tracker
}

pub(super) fn slot_wait(value: Option<&str>) -> Result<Duration> {
    let Some(value) = value else {
        return Ok(Duration::from_secs(900));
    };
    value
        .parse::<u64>()
        .ok()
        .filter(|&seconds| seconds <= 7200 && value.bytes().all(|byte| byte.is_ascii_digit()))
        .map(Duration::from_secs)
        .ok_or_else(|| SLOT_WAIT_ERROR.into())
}

pub(super) fn resolve_cargo_target(
    root: &Path,
    primary: &Path,
    run: &str,
    wait: Duration,
    guard: &MountGuard,
) -> Result<cargo_pool::SlotLease> {
    resolve_with_cap(
        root,
        primary,
        run,
        wait,
        cargo_pool::configured_cap_bytes(),
        guard,
    )
}

pub(super) fn resolve_with_cap(
    root: &Path,
    primary: &Path,
    run: &str,
    wait: Duration,
    cap_bytes: u64,
    #[allow(unused_variables)] guard: &MountGuard,
) -> Result<cargo_pool::SlotLease> {
    let worktree = root.canonicalize().map_err(|e| e.to_string())?;
    let count = cargo_pool::configured_slot_count(primary);
    let slots = cargo_pool::pool_slots(primary, count).map_err(|e| e.to_string())?;
    // Only the paths the pool creates must be plain directories; an ancestor such as
    // `~/.cache` may legitimately be a symlink onto a work drive.
    let pool_root = cargo_pool::pool_root(primary).map_err(|e| e.to_string())?;
    for path in slots.iter().chain(std::iter::once(&pool_root)) {
        if path.starts_with(&worktree)
            || worktree.starts_with(path)
            || path
                .components()
                .any(|c| c == std::path::Component::ParentDir)
            || path.is_symlink()
        {
            return Err("cargo pool must be outside the checkout and must not be a symlink".into());
        }
    }
    #[cfg(target_os = "linux")]
    if let Some(mount) = guard {
        mount.revalidate().map_err(|error| error.to_string())?;
    }
    let mut report = pg_worker_core::disk_hygiene::Report::default();
    let _ = cargo_pool::enforce_pool(primary, cap_bytes, true, &mut report);
    acquire_slot_with_wait(primary, slots.len(), run, wait, guard)
}

/// Wait for a pool lease: an own slot, else the writers' primary shared; only reclaim of the
/// primary while every other slot is leased makes a check wait.
fn acquire_slot_with_wait(
    primary: &Path,
    count: usize,
    run: &str,
    timeout: Duration,
    #[allow(unused_variables)] guard: &MountGuard,
) -> Result<cargo_pool::SlotLease> {
    let started = Instant::now();
    let mut announced = false;
    let result = loop {
        #[cfg(target_os = "linux")]
        let attempt = if let Some(mount) = guard {
            mount.revalidate().map_err(|error| error.to_string())?;
            cargo_pool::acquire_check_slot_with(primary, count, run, None, |path| {
                mount.directory(path).map(Some)
            })
        } else {
            cargo_pool::acquire_check_slot(primary, count, run, None)
        };
        #[cfg(not(target_os = "linux"))]
        let attempt = cargo_pool::acquire_check_slot(primary, count, run, None);
        let busy = match attempt {
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => error,
            result => break result.map_err(|error| format!("cargo pool: {error}")),
        };
        if !announced {
            eprintln!(
                "fast-checks: {busy}; waiting up to {}s for a slot\n{}",
                timeout.as_secs_f64(),
                holder_lines(primary, count)
            );
            announced = true;
        }
        let remaining = timeout.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            break Err(format!(
                "{POOL_BUSY}: {busy}; timed out after {}s waiting for a slot\n{}",
                timeout.as_secs_f64(),
                holder_lines(primary, count)
            ));
        }
        std::thread::sleep(remaining.min(SLOT_RETRY_INTERVAL));
    };
    let waited = started.elapsed().as_secs_f64();
    println!("fast-checks slot wait seconds: {waited:.3}");
    if let (true, Ok(lease)) = (announced, &result) {
        eprintln!(
            "fast-checks: slot {} after {waited:.3} s wait",
            lease.slot_index
        );
    }
    result
}

fn holder_lines(primary: &Path, count: usize) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let records = cargo_pool::slot_holders(primary, count).unwrap_or_default();
    (0..count)
        .map(
            |i| match records.get(i).and_then(|(_, record)| record.as_ref()) {
                Some(record) => format!(
                    "fast-checks: slot {i} held by {} pid={} for {} s",
                    record.run_id,
                    record.pid,
                    now.saturating_sub(record.acquired_at)
                ),
                None => format!("fast-checks: slot {i} lease unreadable"),
            },
        )
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
const TEST_WAIT: Duration = Duration::from_secs(30);

#[cfg(unix)]
#[test]
fn resolve_cargo_target_uses_shared_pool_instead_of_worktree_target() {
    let tmp = tempfile::tempdir().unwrap();
    let worktree = tmp.path().join("wt");
    std::fs::create_dir_all(&worktree).unwrap();
    let primary = tmp.path().join("shared/cargo-target");

    let count = cargo_pool::configured_slot_count(&primary);
    let own: Vec<_> = (1..count)
        .map(|i| {
            resolve_cargo_target(
                &worktree,
                &primary,
                &format!("fc-test-{i}"),
                TEST_WAIT,
                &None,
            )
            .unwrap()
        })
        .collect();
    let pool = cargo_pool::pool_root(&primary).unwrap();
    assert!(own
        .iter()
        .all(|lease| lease.path.starts_with(&pool) && lease.exclusive()));
    let mut paths: Vec<_> = own.iter().map(|lease| lease.path.clone()).collect();
    paths.dedup();
    assert_eq!(paths.len(), own.len(), "every pool slot is leased once");
    // Once the pool slots are taken, checks share the writers' primary instead of waiting.
    let third = resolve_cargo_target(&worktree, &primary, "fc-test-3", TEST_WAIT, &None).unwrap();
    let fourth = resolve_cargo_target(&worktree, &primary, "fc-test-4", TEST_WAIT, &None).unwrap();
    assert_eq!(
        (third.path.as_path(), fourth.path.as_path()),
        (primary.as_path(), primary.as_path())
    );
    assert!(!third.exclusive() && !fourth.exclusive());
    assert!(!worktree.join("rust/target").exists());
    assert_eq!(
        jail_binary(&third.path),
        primary.join(format!("debug/pg-jail{}", std::env::consts::EXE_SUFFIX))
    );
}

#[cfg(test)]
#[path = "fast_check_target_tests.rs"]
mod tests;

#[cfg(unix)]
#[test]
fn symlinked_ancestor_of_the_cache_is_allowed_but_a_symlinked_slot_is_not() {
    let tmp = tempfile::tempdir().unwrap();
    let worktree = tmp.path().join("wt");
    std::fs::create_dir_all(&worktree).unwrap();
    let real = tmp.path().join("drive/cache");
    std::fs::create_dir_all(&real).unwrap();
    let linked = tmp.path().join("cache-link");
    std::os::unix::fs::symlink(&real, &linked).unwrap();
    let lease = resolve_cargo_target(
        &worktree,
        &linked.join("cargo-target"),
        "fc-link",
        TEST_WAIT,
        &None,
    )
    .unwrap();
    assert_eq!(lease.slot_index, 1);
    drop(lease);

    let primary = tmp.path().join("other/cargo-target");
    std::fs::create_dir_all(tmp.path().join("other")).unwrap();
    std::os::unix::fs::symlink(&real, &primary).unwrap();
    let err = resolve_cargo_target(&worktree, &primary, "fc-slot", TEST_WAIT, &None).unwrap_err();
    assert!(err.contains("symlink"), "{err}");
}

#[cfg(unix)]
#[test]
fn rust_test_steps_require_a_positive_test_summary() {
    let tmp = tempfile::tempdir().unwrap();
    let worktree = tmp.path().join("wt");
    std::fs::create_dir_all(&worktree).unwrap();
    let lease = resolve_cargo_target(
        &worktree,
        &tmp.path().join("cache/cargo-target"),
        "fc-test-count",
        TEST_WAIT,
        &None,
    )
    .unwrap();
    let bin = tmp.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let fake = executable_test_support::write_script(
        &bin,
        "cargo",
        "#!/bin/sh\nprintf '%s\\n' \"$TEST_OUTPUT\"\n",
    );
    for args in [
        &["test"][..],
        &["run", "--", "cargo", "test"][..],
        &["+stable", "test"][..],
        &["--locked", "test"][..],
        &["-C", "dir", "test"][..],
    ] {
        for (text, succeeds) in [
            ("test result: ok. 0 passed; 0 failed; 6 ignored", false),
            ("cargo finished successfully", false),
            (
                "test result: ok. 0 passed; 0 failed\ntest result: ok. 2 passed; 0 failed",
                true,
            ),
        ] {
            let status = run_step_with_state(
                Command::new(&fake).args(args).env("TEST_OUTPUT", text),
                fake.to_str().unwrap(),
                &lease,
                None,
            )
            .unwrap();
            assert_eq!(status.success(), succeeds, "{args:?} {text}");
        }
    }
}

#[cfg(unix)]
#[test]
fn a_package_without_tests_cannot_hide_behind_a_sibling() {
    let tmp = tempfile::tempdir().unwrap();
    let worktree = tmp.path().join("wt");
    std::fs::create_dir_all(&worktree).unwrap();
    let lease = resolve_cargo_target(
        &worktree,
        &tmp.path().join("cache/cargo-target"),
        "fc-test-packages",
        TEST_WAIT,
        &None,
    )
    .unwrap();
    let bin = tmp.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let fake = executable_test_support::write_script(
        &bin,
        "cargo",
        "#!/bin/sh\ncase \"$*\" in *empty*) echo 'test result: ok. 0 passed; 0 failed';; *) echo 'test result: ok. 3 passed; 0 failed';; esac\n",
    );
    let run = |packages: &[&str]| {
        let mut command = Command::new(&fake);
        command.arg("test");
        for package in packages {
            command.args(["-p", package]);
        }
        run_step_with_state(&mut command, fake.to_str().unwrap(), &lease, None).unwrap()
    };
    assert!(run(&["busy-a", "busy-b"]).success());
    assert!(!run(&["busy-a", "empty-b"]).success());
    assert!(!run(&["empty-a", "busy-b"]).success());
    let mut command = Command::new("cargo");
    command.args(["test", "-p", "a", "--package=b", "--", "-p", "c"]);
    let singles = split_packages(&command).unwrap();
    let rendered: Vec<Vec<_>> = singles
        .iter()
        .map(|single| {
            single
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect()
        })
        .collect();
    assert_eq!(
        rendered,
        [
            ["test", "-p", "a", "--", "-p", "c"],
            ["test", "-p", "b", "--", "-p", "c"]
        ]
    );
}

#[cfg(unix)]
#[test]
fn run_step_records_lock_wait_sample_only_for_cargo_steps() {
    let tmp = tempfile::tempdir().unwrap();
    let worktree = tmp.path().join("wt");
    std::fs::create_dir_all(&worktree).unwrap();
    let lease = resolve_cargo_target(
        &worktree,
        &tmp.path().join("c/cargo-target"),
        "fc-rec",
        TEST_WAIT,
        &None,
    )
    .unwrap();
    let state = tmp.path().join("state");
    let stderr = b"Blocking waiting for file lock on build directory\n   Compiling x\n";
    let mut timestamps = [20, 180].into_iter();
    let elapsed = observe_stderr(stderr.as_slice(), || timestamps.next().unwrap());
    let (events, waited) = elapsed.finish(200);
    assert_eq!(events, 1);
    assert!(waited >= 150);

    let bin = tmp.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let fake = executable_test_support::write_script(
        &bin,
        "cargo",
        "#!/bin/sh\necho 'Blocking waiting for file lock on build directory' >&2\necho '   Compiling x' >&2\n",
    );
    let mut command = Command::new(&fake);
    let status =
        run_step_with_state(&mut command, fake.to_str().unwrap(), &lease, Some(&state)).unwrap();
    assert!(status.success());
    let summary = cargo_pool::summarize_lock_waits(&state).unwrap();
    assert_eq!(summary.len(), 1);
    let row = summary.values().next().expect("one host row");
    assert_eq!((row.builds, row.blocking_events), (1, 1));

    let mut other = Command::new("true");
    run_step_with_state(&mut other, "true", &lease, Some(&state)).unwrap();
    let after = cargo_pool::summarize_lock_waits(&state).unwrap();
    assert_eq!(after.len(), 1);
    assert_eq!(after.values().next().unwrap().builds, 1);
}

#[cfg(unix)]
#[test]
fn resolve_cargo_target_trims_an_over_cap_idle_slot_before_leasing() {
    let tmp = tempfile::tempdir().unwrap();
    let worktree = tmp.path().join("wt");
    std::fs::create_dir_all(&worktree).unwrap();
    let primary = tmp.path().join("cache/cargo-target");
    let idle = tmp.path().join("cache/cargo-target-pool/slot-1");
    std::fs::create_dir_all(idle.join("debug")).unwrap();
    std::fs::write(idle.join("debug/blob"), vec![0u8; 16384]).unwrap();

    let lease = resolve_with_cap(&worktree, &primary, "fc-trim", TEST_WAIT, 2048, &None).unwrap();
    assert!(!idle.join("debug/blob").exists());
    assert_eq!(lease.path, idle);
}

#[test]
fn jail_binary_uses_the_built_helper_without_a_target_override() {
    let root = std::env::temp_dir();
    // Fast checks supply the resolved build target. Cover both Cargo's default
    // workspace layout and a configured cache with the same helper lookup.
    let suffix = format!("debug/pg-jail{}", std::env::consts::EXE_SUFFIX);
    assert_eq!(
        jail_binary(&root.join("rust/target")),
        root.join("rust/target").join(&suffix)
    );
    assert_eq!(
        jail_binary(&root.join("cache")),
        root.join("cache").join(suffix)
    );
}

#[cfg(unix)]
#[test]
fn executable_fixture_keeps_an_existing_staging_path() {
    let tmp = tempfile::tempdir().unwrap();
    let other = tmp.path().join(".cargo.tmp");
    std::fs::write(&other, "sibling fixture").unwrap();

    let script = executable_test_support::write_script(tmp.path(), "cargo", "#!/bin/sh\nexit 0\n");

    assert_eq!(std::fs::read_to_string(other).unwrap(), "sibling fixture");
    assert!(executable_test_support::spawn(&mut Command::new(script))
        .unwrap()
        .wait()
        .unwrap()
        .success());
}

#[cfg(target_os = "linux")]
#[test]
fn executable_fixture_retries_when_its_write_descriptor_is_open() {
    let tmp = tempfile::tempdir().unwrap();
    let script = executable_test_support::write_script(tmp.path(), "busy", "#!/bin/sh\nexit 0\n");
    let writer = std::fs::OpenOptions::new()
        .write(true)
        .open(&script)
        .unwrap();
    let mut command = Command::new(script);
    assert!(pg_worker_core::stall::is_text_busy(
        &command.spawn().unwrap_err()
    ));

    let mut writer = Some(writer);
    let mut child = pg_worker_core::stall::spawn_retrying_with(
        || command.spawn(),
        |pause| pg_worker_core::stall::release_busy_fixture(&mut writer, pause),
    )
    .unwrap();
    assert!(writer.is_none());
    assert!(child.wait().unwrap().success());
}

#[cfg(all(test, unix))]
#[test]
fn a_child_borrows_only_the_slot_its_parent_holds() {
    let tmp = tempfile::tempdir().unwrap();
    let primary = tmp.path().join("cache/cargo-target");
    let me = std::process::id();
    // Twelve slots: slot-10 and slot-11 sort before slot-2 as text, yet each is found by its name.
    let leases: Vec<_> = (0..12)
        .map(|i| cargo_pool::acquire_slot(&primary, 12, &format!("run-{i}"), None).unwrap())
        .collect();
    for lease in &leases {
        let held = Held::inherited_from(&primary, &lease.path, me).unwrap();
        assert_eq!(
            (held.path.as_path(), held.run_id(), held.slot_index()),
            (
                lease.path.as_path(),
                lease.run_id.as_str(),
                lease.slot_index
            )
        );
    }
    let stranger = Held::inherited_from(&primary, &leases[10].path, me + 1).unwrap_err();
    assert!(stranger.contains("not held by the parent"), "{stranger}");
    let pool = cargo_pool::pool_root(&primary).unwrap();
    for other in [
        pool.join("slot-12"),
        pool.join("slot-1.src"),
        tmp.path().join("elsewhere"),
    ] {
        let unleased = Held::inherited_from(&primary, &other, me).unwrap_err();
        assert!(unleased.contains("names no leased slot"), "{unleased}");
    }
    let record = cargo_pool::slot_lease(&primary, &primary)
        .unwrap()
        .unwrap()
        .1;
    drop(leases);
    std::fs::write(
        cargo_pool::lease_file_path(&primary).unwrap(),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
    let stale = Held::inherited_from(&primary, &primary, me).unwrap_err();
    assert!(stale.contains("no exclusive lease"), "{stale}");
}

#[cfg(target_os = "linux")]
#[test]
fn a_child_and_its_grandchildren_die_with_the_leasing_parent() {
    const ROLE: &str = "PG_TEST_SLOT_TREE_ROLE";
    const DIR: &str = "PG_TEST_SLOT_TREE_DIR";
    const TEST: &str =
        "fast_checks::target::a_child_and_its_grandchildren_die_with_the_leasing_parent";
    let respawn = |role: &str, dir: &std::ffi::OsStr| {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", TEST, "--nocapture"])
            .env(ROLE, role)
            .env(DIR, dir)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command
    };
    match std::env::var(ROLE).as_deref() {
        // The parent holds the slot and runs the child.
        Ok("parent") => {
            let dir = std::env::var_os(DIR).unwrap();
            respawn("child", &dir).spawn().unwrap().wait().unwrap();
            return;
        }
        // The child borrows the slot, so it arms the group kill, then starts a grandchild.
        Ok("child") => {
            let dir = PathBuf::from(std::env::var_os(DIR).unwrap());
            die_with_parent(std::os::unix::process::parent_id()).unwrap();
            let mut grandchild = Command::new("sleep").arg("600").spawn().unwrap();
            std::fs::write(dir.join("grandchild"), grandchild.id().to_string()).unwrap();
            let _ = grandchild.wait();
            return;
        }
        _ => {}
    }
    assert!(
        die_with_parent(std::os::unix::process::parent_id() + 1).is_err(),
        "a parent that is not ours is refused"
    );
    let temp = tempfile::tempdir().unwrap();
    let mut parent = respawn("parent", temp.path().as_os_str()).spawn().unwrap();
    let file = temp.path().join("grandchild");
    let started = Instant::now();
    while !file.exists() {
        assert!(started.elapsed() < Duration::from_secs(30), "no grandchild");
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(100));
    let pid = std::fs::read_to_string(&file).unwrap().trim().to_owned();
    let alive = |pid: &str| {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .is_ok_and(|stat| !stat.rsplit(") ").next().unwrap_or("").starts_with('Z'))
    };
    assert!(alive(&pid), "the grandchild runs while the parent lives");
    parent.kill().unwrap();
    parent.wait().unwrap();
    let started = Instant::now();
    while alive(&pid) {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "grandchild {pid} outlived the parent"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}
