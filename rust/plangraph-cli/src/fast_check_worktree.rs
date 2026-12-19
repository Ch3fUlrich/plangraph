pub(super) use super::snapshot::verify_checkout;
use super::{output, Result, POOL_BUSY};
use pg_worker_core::{
    cargo_build_target::PIN_ENV,
    cargo_pool, fast_check_stamp as receipt,
    git::{git, LocalEnv},
    worktree,
};
use receipt::landing_gate::candidate::Candidate;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, ExitStatus},
    time::{Duration, Instant},
};

/// The child writes one `check` line per executed step into the file this variable names.
pub(super) const RESULTS_ENV: &str = "PG_FAST_CHECK_RESULTS";
/// Remaining shared lease and compiler-admission budget, handed to the owned child.
pub(super) const PREPARE_MILLIS: &str = "PG_FAST_CHECK_PREPARE_MILLIS";

/// The nested check inherits the results file from its owning check process.
#[cfg(target_os = "linux")]
pub(super) fn supervisor_of_owning_check(parent: u32) -> Option<u32> {
    std::env::var_os(RESULTS_ENV)?;
    let stat = std::fs::read_to_string(format!("/proc/{parent}/stat")).ok()?;
    stat.rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()
}

/// On Unix systems without procfs, read the owning check's parent using ps.
#[cfg(all(unix, not(target_os = "linux")))]
pub(super) fn supervisor_of_owning_check(parent: u32) -> Option<u32> {
    std::env::var_os(RESULTS_ENV)?;
    let output = Command::new("ps")
        .args(["-o", "ppid=", "-p", &parent.to_string()])
        .output()
        .ok()?;
    output.status.success().then_some(())?;
    std::str::from_utf8(&output.stdout)
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// Read and remove the child's results; a missing file is no check.
fn read_checks(path: &Path) -> Result<(Vec<receipt::Check>, Option<receipt::BudgetOverrun>)> {
    let text = fs::read_to_string(path).unwrap_or_default();
    let _ = fs::remove_file(path);
    let checks = text
        .lines()
        .filter_map(|line| {
            let mut words = line.strip_prefix("check ")?.split_whitespace();
            let label = words.next()?.to_string();
            let rc = words.next()?.strip_prefix("rc=")?.parse().ok()?;
            let seconds = words.next()?.strip_prefix("wall=")?.parse().ok()?;
            Some(receipt::Check { label, rc, seconds })
        })
        .collect();
    Ok((checks, receipt::read_budget(&text)?))
}

/// The checkout a check runs in.
enum Checkout {
    /// Created for this run and removed after it.
    Disposable(worktree::Detached),
    /// The slot's own checkout, moved to the head in place and kept for the next run, so only
    /// the changed crates rebuild in the slot's warm target.
    Persistent(PathBuf),
}

impl Checkout {
    fn path(&self) -> &Path {
        match self {
            Self::Disposable(owned) => owned.path(),
            Self::Persistent(path) => path,
        }
    }
}

/// Lease a pool slot before any checkout exists, for a head that builds with cargo.
fn lease_slot(
    root: &Path,
    pin: &pg_worker_core::cargo_build_target::Placement,
    head: &str,
    wait: Option<Duration>,
) -> Result<cargo_pool::SlotLease> {
    #[cfg(target_os = "linux")]
    let mount = pg_worker_core::cargo_cache::BuildMount::open(pin).map_err(|e| e.to_string())?;
    #[cfg(not(target_os = "linux"))]
    let mount = None;
    super::target::resolve_cargo_target(
        root,
        &pin.primary,
        &format!("fast-checks {}", &head[..12]),
        wait,
        &mount,
    )
}

/// The persistent checkout of an exclusively leased slot: `slot-1` keeps `slot-1.src`.
pub(super) fn slot_checkout(slot: &Path) -> Result<PathBuf> {
    let name = slot
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("slot requires a directory name")?;
    Ok(slot.with_file_name(format!("{name}.src")))
}

/// Run committed checks in a checkout and publish the stamp only after cleanup.
pub(super) fn run_at(
    root: &Path,
    args: &[String],
    head: &str,
    candidate: Option<Candidate>,
    lane_base: Option<&str>,
) -> Result<()> {
    // Admit builds before creating check state. Foreign repositories can run a Git-only check.
    let selector =
        lane_base.is_some() || candidate.is_some() || super::gate::selector_at(root, head)?;
    let pin = selector.then(super::resolve_placement).transpose()?;
    let encoded = serde_json::to_string(&pin).map_err(|error| error.to_string())?;
    let checkout_head = candidate
        .as_ref()
        .map(|merged| merged.checkout_commit(root))
        .transpose()?;
    let checkout_head = checkout_head.as_deref().unwrap_or(head);
    let tree = git(
        root,
        &[
            "--no-replace-objects",
            "rev-parse",
            &format!("{checkout_head}^{{tree}}"),
        ],
    )
    .map_err(|error| error.to_string())?;
    let source = worktree::detached::git_dir(root).map_err(|error| error.to_string())?;
    let stamp = worktree::fast_check_stamp(root, head).map_err(|error| error.to_string())?;
    let state = stamp.parent().ok_or("stamp directory missing")?;
    fs::create_dir_all(state).map_err(|error| error.to_string())?;
    let local_env = LocalEnv::discover(root).map_err(|error| error.to_string())?;
    let executable = std::env::current_exe().map_err(|error| error.to_string())?;
    let lease_started = Instant::now();
    let wait = if selector {
        super::target::configured_slot_wait(true)?
    } else {
        None
    };
    let lease = if let Some(pin) = &pin {
        super::readiness::phase(
            "lease",
            "started",
            lease_started,
            None,
            None,
            serde_json::Value::Null,
        );
        if let Some(slot) = super::target::Held::from_supervisor(&pin.primary)? {
            Some(slot)
        } else {
            lease_slot(root, pin, head, wait)
                .map_err(|error| match error.split_once('\n') {
                    // Keep the holders with the busy outcome of the owned check.
                    Some((summary, holders)) if summary.starts_with(POOL_BUSY) => {
                        format!("{POOL_BUSY}: nothing checked; no receipt for {head}\n{holders}")
                    }
                    _ => error,
                })
                .map(|lease| {
                    lease
                        .exclusive()
                        .then(|| super::target::Held::leased(lease))
                })?
        }
    } else {
        None
    };
    if selector {
        let slot = lease.as_ref().map(super::target::SlotRef::slot_index);
        super::readiness::phase(
            "lease",
            "completed",
            lease_started,
            slot,
            None,
            serde_json::Value::Null,
        );
    }
    let owned = match &lease {
        Some(lease) if lease.warm_slot() => {
            let src = slot_checkout(&lease.path)?;
            match worktree::refresh_persistent(root, &src, checkout_head) {
                Ok(()) => Checkout::Persistent(src),
                Err(pg_worker_core::git::GitError::Io(error))
                    if error.kind() == std::io::ErrorKind::AlreadyExists =>
                {
                    eprintln!("{error}; reserving a disposable checkout");
                    Checkout::Disposable(
                        worktree::Detached::add(root, checkout_head, "fast")
                            .map_err(|error| error.to_string())?,
                    )
                }
                Err(error) => return Err(error.to_string()),
            }
        }
        _ => Checkout::Disposable(
            worktree::Detached::add(root, checkout_head, "fast")
                .map_err(|error| error.to_string())?,
        ),
    };
    let checkout = owned.path().to_path_buf();
    let results = state.join(format!("results-{}-{head}", std::process::id()));
    let mut check = Command::new(executable);
    check
        .env(RESULTS_ENV, &results)
        .env_remove(PIN_ENV)
        .envs(selector.then_some((PIN_ENV, encoded)))
        .current_dir(&checkout)
        .arg("fast-checks")
        .args(args.iter().filter(|arg| arg.as_str() != "--owned-worktree"));
    if let Some(base) = lane_base {
        check.args(["--base", base]);
    }
    match &lease {
        Some(lease) => check.env(super::LEASED_SLOT_ENV, &lease.path),
        None => check.env_remove(super::LEASED_SLOT_ENV),
    };
    local_env.scrub(&mut check);
    let checked = (|| {
        let identity = worktree::detached::git_dir(&checkout).map_err(|error| error.to_string())?;
        if identity == source {
            return Err("FC-REFUSED: check shares the source worktree identity".into());
        }
        verify_checkout(&local_env, &checkout, &identity, checkout_head, &tree)?;
        check.env(
            PREPARE_MILLIS,
            wait.unwrap_or(super::readiness::DEFAULT_PREPARE_BUDGET)
                .saturating_sub(lease_started.elapsed())
                .as_millis()
                .to_string(),
        );
        let status = pin
            .as_ref()
            .map_or(Ok(()), |pin| pin.revalidate())
            .and_then(|()| check.status());
        verify_checkout(&local_env, &checkout, &identity, checkout_head, &tree)?;
        status.map_err(|error| error.to_string())
    })();
    // A checkout Git could not remove stays registered on disk for disk hygiene.
    if let Checkout::Disposable(owned) = owned {
        owned
            .remove()
            .map_err(|error| format!("owned worktree cleanup: {error}"))?;
    }
    drop(lease);
    let status = checked.inspect_err(|_| {
        let _ = fs::remove_file(&results);
        let _ = fs::remove_file(results.with_extension("compile.json"));
    })?;
    let compiled = results.with_extension("compile.json");
    if compiled.is_file() {
        fs::rename(&compiled, stamp.with_extension("compile.json"))
            .map_err(|error| error.to_string())?;
    }
    settle_at(root, head, &tree, &results, status, candidate, lane_base)
}

/// Publish the check result under the scope and inputs used by the child.
pub(super) fn settle_at(
    root: &Path,
    head: &str,
    tree: &str,
    results: &Path,
    status: ExitStatus,
    candidate: Option<Candidate>,
    lane_base: Option<&str>,
) -> Result<()> {
    if status.code() != Some(receipt::BUSY_EXIT) {
        if let Some(candidate) = candidate {
            let (mut checks, budget) = read_checks(results)?;
            record_failed_exit(&mut checks, status);
            return super::lane_gate::settle_candidate(
                root, head, candidate, tree, &checks, budget, status,
            );
        }
        if let Some(base) = lane_base {
            let (mut checks, budget) = read_checks(results)?;
            record_failed_exit(&mut checks, status);
            return super::lane_gate::settle_lane(root, head, base, tree, &checks, budget, status);
        }
    }
    settle(root, head, Some(tree), results, status)
}

/// Publish checks with their verified checkout tree, when the caller ran in a reservation.
pub(super) fn settle(
    root: &Path,
    head: &str,
    tree: Option<&str>,
    results: &Path,
    status: ExitStatus,
) -> Result<()> {
    let (mut checks, budget) = read_checks(results)?;
    if status.code() == Some(receipt::BUSY_EXIT) && checks.is_empty() {
        return Err(format!(
            "{POOL_BUSY}: nothing checked; no receipt for {head}"
        ));
    }
    record_failed_exit(&mut checks, status);
    // Publish the outcome of completed or failed checks so push and review can read it.
    match tree {
        Some(tree) => receipt::publish_owned(root, head, tree, &checks, budget)?,
        None => receipt::publish_with_budget(root, head, &checks, budget)?,
    };
    check_status(head, status, || {
        format!("owned worktree checks failed ({status})")
    })
}

/// Keep a receipt red if the child failed before reporting a failing check.
fn record_failed_exit(checks: &mut Vec<receipt::Check>, status: ExitStatus) {
    if !status.success() && checks.iter().all(|check| check.rc == 0) {
        checks.push(receipt::Check {
            label: "fast-checks".into(),
            rc: status.code().unwrap_or(-1),
            seconds: 0.0,
        });
    }
}

/// Preserve a loaded-host retry exit after the appropriate receipt is published.
pub(super) fn check_status(
    head: &str,
    status: ExitStatus,
    failure: impl FnOnce() -> String,
) -> Result<()> {
    match status.code() {
        Some(0) => Ok(()),
        Some(receipt::HOST_BUSY_EXIT) => Err(format!(
            "{}: affected tests timed out for {head}",
            receipt::HOST_BUSY
        )),
        _ => Err(failure()),
    }
}

#[cfg(test)]
pub(super) fn fixture_status(passed: bool) -> ExitStatus {
    let arg = if passed { "--version" } else { "--bad" };
    Command::new("git").arg(arg).output().unwrap().status
}

/// Include local edits for interactive validation; an owned checkout has no such edits.
pub(super) fn diff_paths(root: &Path, merge_base: &str) -> Result<Vec<String>> {
    let tracked = output(
        root,
        &[
            "git".into(),
            "diff".into(),
            "--name-only".into(),
            "--no-renames".into(),
            "-z".into(),
            merge_base.into(),
        ],
    )?;
    let untracked = output(
        root,
        &[
            "git".into(),
            "ls-files".into(),
            "--others".into(),
            "--exclude-standard".into(),
            "-z".into(),
        ],
    )?;
    let local_inputs = untracked.split('\0').filter(|path| !writer_output(path));
    Ok(tracked
        .split('\0')
        .chain(local_inputs)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect())
}

/// Keep the writer's run status and logs out of the untracked input inventory.
fn writer_output(path: &str) -> bool {
    path.strip_prefix("reviews/")
        .is_some_and(|name| name == "status.txt" || (!name.contains('/') && name.ends_with(".log")))
}

#[cfg(test)]
#[test]
fn a_slot_keeps_its_checkout_beside_it_outside_slot_discovery() {
    let slot = Path::new("/cache/cargo-target-pool/slot-2");
    let src = slot_checkout(slot).unwrap();
    assert_eq!(src, Path::new("/cache/cargo-target-pool/slot-2.src"));
    // A name with a dot is not a pool slot, so trim and discovery leave the checkout alone.
    assert!(src.file_name().unwrap().to_str().unwrap().contains('.'));
}

/// Generated writer outputs must not widen the plan for otherwise bounded local edits.
#[cfg(test)]
#[test]
fn local_diff_keeps_source_edits_and_omits_untracked_writer_outputs() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    git(root, &["init", "-q"]).unwrap();
    fs::create_dir(root.join("reviews")).unwrap();
    fs::write(root.join("reviews/tracked.log"), "base").unwrap();
    git(root, &["add", "reviews/tracked.log"]).unwrap();
    let tree = git(root, &["write-tree"]).unwrap();
    for path in [
        "reviews/tracked.log",
        "reviews/status.txt",
        "reviews/check.log",
        "reviews/notes.md",
        "source.rs",
    ] {
        fs::write(root.join(path), "changed").unwrap();
    }
    assert_eq!(
        diff_paths(root, &tree).unwrap(),
        ["reviews/tracked.log", "reviews/notes.md", "source.rs"]
    );
}
