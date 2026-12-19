#[cfg(target_os = "linux")]
use pg_worker_core::{
    cargo_build_target::{self, BuildRoot, Sample},
    disk_hygiene::{
        self, Budget, Candidate, Guards, HygieneInventory, HygieneReport, ReclaimChecks, Thresholds,
    },
    disk_runtime, sweep_facts, work_disks,
};
#[cfg(target_os = "linux")]
use std::{
    env, io,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[cfg(target_os = "linux")]
#[path = "pg_disk_hygiene/transient_units.rs"]
mod transient_units;

#[cfg(target_os = "linux")]
#[path = "pg_disk_hygiene/copies.rs"]
mod copies;

#[cfg(any(windows, test))]
#[path = "pg_disk_hygiene/windows.rs"]
mod windows_hygiene;

#[cfg(windows)]
use windows_hygiene::run;

#[cfg(target_os = "linux")]
fn execute(
    args: &[String],
    state: &Path,
    budget: &Budget<'_>,
    started: Duration,
) -> io::Result<HygieneReport> {
    let home = env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other("HOME unset"))?;
    let units = sweep_facts::systemd_user_dir()?;
    execute_with(
        args,
        state,
        &home,
        &units,
        work_disks::configured_mounts(),
        budget,
        started,
        disk_runtime::hygiene_references,
        disk_runtime::disk_space,
        || {
            let temp = env::temp_dir();
            let tmp = Path::new("/tmp");
            let scratch = std::iter::once(temp.as_path())
                .chain((temp != tmp).then_some(tmp))
                .map(Path::to_path_buf)
                .collect();
            let shm = Some(PathBuf::from("/dev/shm"));
            Ok((
                scratch,
                pg_worker_core::cargo_cache::shared_cache_roots()?,
                shm,
            ))
        },
        cargo_build_target::inventory(),
    )
}

#[cfg(target_os = "linux")]
#[allow(clippy::too_many_arguments)]
fn execute_with(
    args: &[String],
    state: &Path,
    home: &Path,
    unit_dir: &Path,
    mounts: Vec<PathBuf>,
    budget: &Budget<'_>,
    started: Duration,
    inventory: impl Fn(Instant) -> io::Result<HygieneInventory>,
    sample: impl Fn(&Path) -> io::Result<disk_runtime::DiskSpace>,
    caches: impl FnOnce() -> io::Result<(Vec<PathBuf>, Vec<PathBuf>, Option<PathBuf>)>,
    build: (Vec<BuildRoot>, Vec<Sample>),
) -> io::Result<HygieneReport> {
    let (mut repo, mut pins) = (None, None);
    let mut roots = Vec::new();
    let (mut tmp_root, mut shm_root) = (None, None);
    let (mut apply, mut dry) = (false, false);
    let mut thresholds = Thresholds::default();
    let mut cap = pg_worker_core::cargo_pool::configured_cap_bytes();
    let mut args = args.iter();
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--alarm-free-bytes" | "--cleanup-free-bytes" | "--shared-target-cap-bytes" => {
                let value: u64 = args
                    .next()
                    .ok_or_else(|| io::Error::other("missing option value"))?
                    .parse()
                    .map_err(io::Error::other)?;
                match flag.as_str() {
                    "--alarm-free-bytes" => thresholds.alarm_free_bytes = value,
                    "--cleanup-free-bytes" => thresholds.cleanup_free_bytes = value,
                    _ => cap = value,
                }
            }
            "--apply" => apply = true,
            "--dry-run" => dry = true,
            "--repo" | "--root" | "--pins" | "--tmp-root" | "--shm-root" | "--state" => {
                let value = PathBuf::from(
                    args.next()
                        .filter(|value| !value.is_empty())
                        .ok_or_else(|| io::Error::other("missing option value"))?,
                );
                match flag.as_str() {
                    "--repo" => repo = Some(value),
                    "--root" => roots.push(value),
                    "--pins" => pins = Some(value),
                    "--tmp-root" => tmp_root = Some(value),
                    "--shm-root" => shm_root = Some(value),
                    _ => {}
                }
            }
            _ => return Err(io::Error::other("unknown option")),
        }
    }
    if apply && dry {
        return Err(io::Error::other("conflicting --apply --dry-run"));
    }
    let repo = repo.ok_or_else(|| io::Error::other("--repo required"))?;
    if roots.is_empty() {
        return Err(io::Error::other("--root required"));
    }
    let pins = pins.ok_or_else(|| io::Error::other("--pins required"))?;
    let thresholds = thresholds.validate()?;
    let mut report = HygieneReport::new(started, !apply);
    let (mounted, skipped) = build;
    for row in &skipped {
        let name = row.mount.display();
        let reason = row.reason.as_deref().unwrap_or_default();
        report.summary.skipped.push(format!("{name}: {reason}"));
        report.keep_boundary(row.mount.clone(), "root_unavailable");
    }
    let mut managed = Vec::new();
    for mount in mounts {
        let root = work_disks::worktree_root(&mount);
        if work_disks::mounted_space(&mount).is_ok() {
            managed.push(root.clone());
            roots.push(root);
        } else {
            report.keep_boundary(root, "root_unavailable");
        }
    }
    Guards::load_reporting(&pins, state, |run, reason| {
        report
            .summary
            .skipped
            .push(format!("{}: {reason}", run.to_string_lossy()));
    })?;
    let fast_checks =
        pg_worker_core::worktree::fast_check_state_dir(&repo).map_err(io::Error::other)?;
    roots.extend(
        [state.join("runs"), state.join("worktrees"), fast_checks]
            .into_iter()
            .filter(|path| path.is_dir()),
    );
    roots.retain_mut(|root| {
        let Ok(path) = root.canonicalize() else {
            report.keep_boundary(root.clone(), "root_unavailable");
            return false;
        };
        *root = path;
        true
    });
    let (mut scratch, mut shared, mut shm) = caches()?;
    let legacy_primary = shared.first().cloned();
    let affected = mounted
        .iter()
        .map(|row| &row.mount)
        .chain(skipped.iter().map(|row| &row.mount));
    for mount in affected.filter(|path| path.is_absolute() && path.parent().is_some()) {
        shared.retain(|path| !pg_worker_core::cargo_cache::under_roots(path, &[mount]));
    }
    // A scratch root named on the command line replaces the host's /tmp and /dev/shm alike.
    if let Some(root) = tmp_root {
        scratch = vec![root];
        shm = None;
    }
    shm = shm_root.or(shm);
    let repo = repo.canonicalize()?;
    let layout = disk_hygiene::Layout {
        repo: &repo,
        roots: &roots,
        scratch: &scratch,
        shared: &shared,
        home,
        cache: None,
        shm: shm.as_deref(),
        cap,
    };
    // Report incomplete process evidence once per run.
    let reader_fault = std::cell::RefCell::new(None);
    let fatal_inventory = std::cell::RefCell::new(None::<String>);
    let unreadable_own_processes = std::cell::Cell::new(0);
    let inventory = |end| {
        if let Some(fault) = fatal_inventory.borrow().as_ref() {
            return Err(io::Error::other(fault.clone()));
        }
        inventory(end)
            .inspect(|rows| {
                unreadable_own_processes.set(
                    unreadable_own_processes
                        .get()
                        .max(rows.unreadable_own_processes),
                );
                if let Some(fault) = &rows.degraded {
                    reader_fault
                        .borrow_mut()
                        .get_or_insert_with(|| fault.clone());
                }
            })
            .and_then(HygieneInventory::require_readable)
            .inspect_err(|error| {
                *fatal_inventory.borrow_mut() = Some(error.to_string());
            })
    };
    let tick = (budget.clock)();
    let initial = inventory(budget.start + budget.rank_for);
    let inventory_seconds = (budget.clock)().duration_since(tick).as_secs_f64();
    let candidates = layout.discover_with_build_mounts(
        &mut report,
        budget,
        thresholds,
        &sample,
        initial.as_ref().ok(),
        (&mounted, &skipped),
        legacy_primary.as_deref(),
    )?;
    let initial = std::cell::RefCell::new(Some(initial));
    let inventory = |end| {
        initial
            .borrow_mut()
            .take()
            .unwrap_or_else(|| inventory(end))
    };
    let load = || {
        let units = sweep_facts::unit_file_refs(unit_dir, home)?;
        // WorkingDirectory=%h protects the directory itself, leaving its descendants eligible.
        let units = units.into_iter().map(|r| r.path);
        let units = units.filter(|path| !home.starts_with(path)).collect();
        Ok::<_, io::Error>((Guards::load(&pins, state)?, units))
    };
    let is_protected = |item: &Candidate, (guards, units): &(Guards, Vec<PathBuf>)| {
        let unit_pins = Guards {
            pinned: units
                .iter()
                .filter(|path| item.boundary != repo || **path != repo)
                .cloned()
                .collect(),
            live: vec![],
        };
        if guards.pin_protects(&item.scope) || unit_pins.pin_protects(&item.scope) {
            Some("pinned")
        } else if guards.protects(&item.scope) {
            Some("busy")
        } else {
            None
        }
    };
    // Ranking can share a snapshot. Publishers can change any of these files within the interval,
    // including replacing an existing record, so the final guard reloads their contents.
    let loaded = std::cell::RefCell::new(None);
    let protection = |item: &Candidate, end| {
        let mut loaded = loaded.borrow_mut();
        let now = (budget.clock)();
        if loaded
            .as_ref()
            .is_none_or(|(at, _)| now.duration_since(*at) >= budget.refresh_for)
        {
            *loaded = Some((now, load()?));
        }
        match is_protected(item, &loaded.as_ref().unwrap().1) {
            Some(reason) => Ok(Some(reason)),
            None => layout.protection(item, state, end),
        }
    };
    let final_protection = |item: &Candidate, end| {
        if let Some(reason) = layout.protection(item, state, end)? {
            return Ok(Some(reason));
        }
        Ok(is_protected(item, &load()?))
    };
    let free = |path: &Path| sample(path).map(|space| space.free);
    let checks = ReclaimChecks {
        protection: &protection,
        inventory: &inventory,
        space: &free,
    };
    let usable = disk_hygiene::reclaim_with_final_protection(
        &mut report,
        candidates,
        budget,
        &checks,
        &final_protection,
        Some(state),
    );
    let usable = std::cell::Cell::new(usable);
    report
        .stage_durations
        .insert("inventory", inventory_seconds);
    report.sample_devices(free);
    let end = budget.start + budget.pass_for;
    if usable.get() {
        for root in &roots {
            use std::os::unix::fs::MetadataExt;
            let id = root.metadata()?.dev();
            let Some(device) = report.devices.get_mut(&id) else {
                continue;
            };
            let floor = Some(device.cleanup_floor_bytes);
            let at_floor = device.start_free_bytes < floor && device.end_free_bytes >= floor;
            if at_floor || device.end_free_bytes.is_none() || (budget.clock)() >= end {
                continue;
            }
            let maintenance = disk_hygiene::sweep_checked_in(
                &repo,
                root,
                &Guards::default(),
                SystemTime::now(),
                u64::MAX,
                thresholds,
                apply,
                Some(state),
                |tree| {
                    let item = Candidate::new(tree.to_path_buf(), root.clone(), SystemTime::now())?;
                    if !usable.get() || (budget.clock)() >= end {
                        return Ok(false);
                    }
                    let facts = inventory(end).inspect_err(|_| usable.set(false))?;
                    Ok(!facts.blocks(tree)
                        && final_protection(&item, end)?.is_none()
                        && (!apply || (tree.to_str().is_some() && budget.before_unlink(end))))
                },
            )?;
            device.freed_bytes = device.freed_bytes.saturating_add(maintenance.freed_bytes);
            report.summary.actions.extend(maintenance.actions);
            report.summary.skipped.extend(maintenance.skipped);
            if maintenance.freed_bytes > 0 {
                report.sample_devices(free);
            }
        }
    }
    if usable.get() && (budget.clock)() < end {
        let (maintenance, freed) = disk_hygiene::sweep_finished_runs_with_units(
            state,
            &pins,
            SystemTime::now(),
            end,
            apply,
            inventory,
            &managed,
            |tree| {
                let (_, units) = load()?;
                Ok(Guards {
                    pinned: units,
                    live: vec![],
                }
                .pin_protects(tree))
            },
        )?;
        if maintenance.freed_bytes != 0 {
            for (id, bytes) in freed {
                if let Some(device) = report.devices.get_mut(&id) {
                    device.freed_bytes = device.freed_bytes.saturating_add(bytes);
                }
            }
            report.sample_devices(free);
        }
        report.summary.actions.extend(maintenance.actions);
        report.summary.skipped.extend(maintenance.skipped);
    }
    if usable.get() && (budget.clock)() < end {
        use std::os::unix::fs::MetadataExt as _;
        let mut removed = false;
        let copies = pg_worker_core::work_copies::reap_disposable(
            Some(state),
            end,
            apply,
            copies::guard(end, budget.clock, &pins, state, inventory),
            |path, bytes| {
                removed = true;
                let device = path.parent().and_then(|parent| parent.metadata().ok());
                if let Some(row) = device.and_then(|meta| report.devices.get_mut(&meta.dev())) {
                    row.freed_bytes = row.freed_bytes.saturating_add(bytes);
                } else {
                    report.summary.freed_bytes = report.summary.freed_bytes.saturating_add(bytes);
                }
            },
        );
        if removed {
            report.sample_devices(free);
        }
        match copies {
            Ok(copies) => {
                report.summary.actions.extend(copies.actions);
                report.summary.skipped.extend(copies.skipped);
            }
            Err(error) => report
                .summary
                .skipped
                .push(format!("disposable work-copy cleanup unavailable: {error}")),
        }
    }
    report.sync_timing(budget);
    let unreadable_own_processes = unreadable_own_processes.get();
    if unreadable_own_processes != 0 {
        report.summary.skipped.push(format!(
            "{unreadable_own_processes} unreadable processes owned by the hygiene user"
        ));
    }
    if let Some(fault) = fatal_inventory.take().or_else(|| reader_fault.take()) {
        report.summary.alarm = true;
        if apply {
            report.summary.error.get_or_insert_with(|| fault.clone());
        }
        report.process_reader = Some(fault);
    }
    let diagnostic_start = (budget.clock)();
    if diagnostic_start < end {
        shared.extend(mounted.into_iter().map(|row| row.primary));
        pg_worker_core::disk_watermark::record_configured(
            state,
            roots,
            &shared,
            &scratch,
            &mut report,
            || (budget.clock)() < end,
        );
    }
    let elapsed = (budget.clock)().duration_since(diagnostic_start);
    report
        .stage_durations
        .insert("diagnostics", elapsed.as_secs_f64());
    Ok(report)
}
#[cfg(target_os = "linux")]
fn run() -> io::Result<()> {
    let budget = Budget::new(Instant::now(), &Instant::now);
    let started = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?;
    let args: Vec<_> = env::args().skip(1).collect();
    // Resolve the report destination before parsing/collecting any fallible facts.
    let state = args
        .windows(2)
        .rfind(|a| a[0] == "--state")
        .filter(|a| !a[1].is_empty())
        .map(|a| PathBuf::from(&a[1]))
        .or_else(|| {
            env::var_os("PLANGRAPH_SPAWN_STATE")
                .filter(|path| !path.is_empty())
                .map(PathBuf::from)
        })
        .or_else(|| env::var_os("HOME").map(|p| PathBuf::from(p).join(".local/state/plangraph")))
        .ok_or_else(|| io::Error::other("HOME or --state required to write report"))?;
    let mut report = execute(&args, &state, &budget, started).unwrap_or_else(|error| {
        let mut report = HygieneReport::new(started, !args.iter().any(|a| a == "--apply"));
        report.summary.alarm = true;
        report.summary.error = Some(error.to_string());
        report
    });
    transient_units::cleanup(&mut report.summary, budget.start + budget.pass_for);
    let (bytes, queued) =
        report.persist(&state, pg_worker_core::host_link::disk_hygiene_alert_host);
    if let Err(error) = &queued {
        eprintln!("ALERT disk hygiene enqueue failed: {error}");
    }
    println!("{}", String::from_utf8_lossy(&bytes?));
    queued?;
    if report.summary.error.is_none() {
        if let Some(fault) = &report.process_reader {
            eprintln!("ALERT disk hygiene: {fault}");
        }
    }
    report
        .summary
        .error
        .map_or(Ok(()), |error| Err(io::Error::other(error)))
}
fn main() -> std::process::ExitCode {
    #[cfg(not(any(target_os = "linux", windows)))]
    fn run() -> std::io::Result<()> {
        Err(std::io::Error::other("disk hygiene requires Linux"))
    }
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ALERT disk hygiene: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
#[path = "pg_disk_hygiene/tests.rs"]
mod pressure_tests;

#[cfg(all(test, target_os = "linux"))]
#[path = "pg_disk_hygiene/protection_tests.rs"]
mod protection_tests;

#[cfg(all(test, target_os = "linux"))]
#[path = "pg_disk_hygiene/review_cache_tests.rs"]
mod review_cache_tests;

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::{fs, time::Duration};

    #[test]
    fn cli_arguments_sweep_two_roots_even_with_an_offline_mount() {
        let fixture = tempfile::tempdir().unwrap();
        let path = |name| fixture.path().join(name);
        let repo = path("repo");
        fs::create_dir(&repo).unwrap();
        let git = |args: &[&str]| {
            pg_worker_core::host_command::output(
                pg_worker_core::git_test_support::command(&repo)
                    .args([
                        "-c",
                        "user.name=Fixture",
                        "-c",
                        "user.email=test@example.invalid",
                    ])
                    .args(args),
                Duration::from_secs(10),
            )
            .unwrap();
        };
        git(&["init", "-q"]);
        fs::write(repo.join(".gitignore"), "target/\n").unwrap();
        git(&["add", ".gitignore"]);
        git(&["commit", "-qm", "fixture"]);
        let mut expected = Vec::new();
        let roots = [path("first"), path("second")];
        let head = disk_hygiene::git(&repo, &["rev-parse", "HEAD"]).unwrap();
        let stamp = pg_worker_core::worktree::fast_check_stamp(&repo, head.trim()).unwrap();
        let stranded = stamp.with_file_name("check-stranded-fast");
        let siblings = [roots[0].join("lane"), roots[1].join("lane")];
        for tree in siblings.iter().chain([&stranded]) {
            fs::create_dir_all(tree.parent().unwrap()).unwrap();
            git(&["worktree", "add", "--detach", tree.to_str().unwrap()]);
            let target = tree.join("target");
            fs::create_dir(&target).unwrap();
            fs::write(target.join("cache"), "cached").unwrap();
            let past = SystemTime::now() - Duration::from_secs(25 * 3600);
            for file in [
                tree,
                &tree.join(".git"),
                &tree.join(".gitignore"),
                &target,
                &target.join("cache"),
            ] {
                fs::File::open(file).unwrap().set_modified(past).unwrap();
            }
            if tree != &stranded {
                expected.push(target);
            }
        }
        let pins = path("pins.json");
        fs::write(&pins, "[]").unwrap();
        let offline = path("offline");
        let args = [
            "--repo",
            repo.to_str().unwrap(),
            "--pins",
            pins.to_str().unwrap(),
            "--root",
            roots[0].to_str().unwrap(),
            "--root",
            roots[1].to_str().unwrap(),
            "--alarm-free-bytes",
            "1",
            "--cleanup-free-bytes",
            "18446744073709551615",
            "--dry-run",
        ]
        .map(str::to_owned);
        let report = execute_with(
            &args,
            fixture.path(),
            fixture.path(),
            &path("units"),
            vec![offline.clone()],
            &Budget::new(Instant::now(), &Instant::now),
            Duration::ZERO,
            |_| Ok(HygieneInventory::default()),
            disk_runtime::disk_space,
            || Ok((vec![], vec![], None)),
            Default::default(),
        )
        .unwrap();
        assert!(report.summary.alarm);
        assert!(report.kept.iter().any(|row| row.path.starts_with(&offline)));
        for target in expected {
            assert!(report
                .summary
                .actions
                .iter()
                .any(|message| message.contains(target.to_str().unwrap())));
            assert!(target.is_dir());
            fs::remove_dir_all(target).unwrap();
        }
        fs::write(&stamp, &head).unwrap();
        let mut args = args;
        *args.last_mut().unwrap() = "--apply".into();
        let report = execute_with(
            &args,
            fixture.path(),
            fixture.path(),
            &path("units"),
            vec![],
            &Budget::new(Instant::now(), &Instant::now),
            Duration::ZERO,
            |_| Ok(HygieneInventory::default()),
            disk_runtime::disk_space,
            || Ok((vec![], vec![], None)),
            Default::default(),
        )
        .unwrap();
        assert!(!stranded.exists(), "{report:?}");
        assert!(report.time_to_first_removal.is_some() && !report.first_removal_deadline_missed);
        assert_eq!(fs::read_to_string(&stamp).unwrap(), head);
        let listing = disk_hygiene::git(&repo, &["worktree", "list", "--porcelain"]).unwrap();
        assert!(!listing.contains("check-stranded-fast"), "{listing}");
    }
    /// A cargo target slot of 802 bytes: a stale build unit and a newer one that stays.
    pub(super) fn slot(path: &Path) {
        let old = SystemTime::now() - Duration::from_secs(2 * 86_400);
        fs::create_dir_all(path).unwrap();
        fs::write(path.join(".rustc_info.json"), r#"{"rustc_fingerprint":0}"#).unwrap();
        for (name, extra) in [("1111111111111111", 10_000), ("2222222222222222", 0)] {
            let unit = path.join("debug/build").join(format!("foo-{name}"));
            fs::create_dir_all(&unit).unwrap();
            fs::write(unit.join("output"), [0u8; 400]).unwrap();
            for file in [unit.join("output"), unit.clone()] {
                let at = old - Duration::from_secs(extra);
                fs::File::open(file).unwrap().set_modified(at).unwrap();
            }
        }
        fs::write(path.join("debug/.cargo-lock"), "").unwrap();
        for file in [
            ".rustc_info.json",
            "debug/.cargo-lock",
            "debug/build",
            "debug",
            "",
        ] {
            let file = path.join(file);
            fs::File::open(file).unwrap().set_modified(old).unwrap();
        }
    }

    #[test]
    fn execute_with_trims_configured_and_fallback_review_pools() {
        let fixture = tempfile::tempdir().unwrap();
        let path = |name: &str| fixture.path().join(name);
        let repo = path("repo");
        fs::create_dir(&repo).unwrap();
        for args in [
            &["init", "-q"][..],
            &["commit", "-qm", "x", "--allow-empty"],
        ] {
            pg_worker_core::host_command::output(
                pg_worker_core::git_test_support::command(&repo)
                    .args(["-c", "user.name=F", "-c", "user.email=f@example.invalid"])
                    .args(args),
                Duration::from_secs(10),
            )
            .unwrap();
        }
        fs::write(path("pins.json"), "[]").unwrap();
        fs::create_dir(path("first")).unwrap();
        let home = path("home");
        let primary = path("cache/cargo-target");
        let fallback = home.join(".cache/plangraph/cargo-target");
        fs::create_dir_all(&primary).unwrap();
        fs::write(primary.join("file"), [0u8; 100]).unwrap();
        let pools: Vec<_> = [&primary, &fallback]
            .map(|target| pg_worker_core::cargo_pool::pool_root(target).unwrap())
            .into();
        for pool in &pools {
            for id in ["a", "b", "c", "d"] {
                slot(&pool.join(format!("slot-review-{id}")));
            }
            // An ordinary slot below its cap: only the review budget is this run's business.
            slot(&pool.join("slot-1"));
        }
        let mut report = None;
        for flag in ["--dry-run", "--apply"] {
            let args = [
                "--repo",
                repo.to_str().unwrap(),
                "--pins",
                path("pins.json").to_str().unwrap(),
                "--root",
                path("first").to_str().unwrap(),
                "--alarm-free-bytes",
                "1",
                "--cleanup-free-bytes",
                "2",
                "--shared-target-cap-bytes",
                "1000",
                flag,
            ]
            .map(str::to_owned);
            let scratch = vec![path("cache")];
            let shared = vec![primary.clone()];
            let result = execute_with(
                &args,
                fixture.path(),
                &home,
                &path("units"),
                vec![],
                &Budget::new(Instant::now(), &Instant::now),
                Duration::ZERO,
                |_| Ok(HygieneInventory::default()),
                |_| {
                    Ok(disk_runtime::DiskSpace {
                        free: 100,
                        total: 100,
                    })
                },
                || Ok((scratch, shared, None)),
                Default::default(),
            )
            .unwrap();
            let evictions = result
                .summary
                .actions
                .iter()
                .filter(|a| a.contains("pool_evict"))
                .count();
            assert_eq!(evictions, 2, "one per review pool: {result:?}");
            report = Some(result);
        }
        let report = report.unwrap();
        assert!(
            report
                .devices
                .values()
                .map(|row| row.freed_bytes)
                .sum::<u64>()
                >= 800,
            "{report:?}"
        );
        for pool in &pools {
            let left = fs::read_dir(pool)
                .unwrap()
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().starts_with("slot-review-"))
                .map(|e| pg_worker_core::disk_hygiene::scan(&e.path()).unwrap().0)
                .sum::<u64>();
            assert!(left <= 3000, "{left} bytes kept in {}", pool.display());
            assert!(pool.join("slot-1/debug").is_dir(), "ordinary slot kept");
            assert!(
                fs::read_dir(pool.join("slot-review-a")).is_ok(),
                "slot directories are the launch owner's"
            );
        }
    }
}
