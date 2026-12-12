//! Thin I/O adapter. No selection logic belongs here; these calls can become activities.
use super::adapters::{Adapters, Env, Keeper, Transport};
use super::deadline::{check_work, Deadlines, DEADLINE};
use super::{capacity, sources, *};
use pg_worker_core::host_launch::feeder_off;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Debug)]
pub(super) struct Options {
    pub(super) dry: bool,
    pub(super) readback: bool,
    live: bool,
    policy: PathBuf,
    facts: PathBuf,
    rules: PathBuf,
    repo: PathBuf,
    /// Where `--live-facts` reads the kernel counters; tests point it at a fixture.
    pub(super) proc: PathBuf,
    /// Opens `<proc>/pressure/cpu`; tests inject an error here.
    pub(super) open_psi: capacity::OpenPsi,
    clock: fn() -> i64,
    pub(super) cpu_count: fn() -> std::io::Result<usize>,
    pub(super) disk_usage: fn(&Path) -> std::io::Result<u64>,
    local_quota: sources::LocalQuota,
}
fn options(home: &Path, args: &[String]) -> Result<Options, String> {
    let mut o = Options {
        dry: false,
        readback: false,
        live: false,
        policy: "deploy/feeder/policy.toml".into(),
        facts: home.join(".config/plangraph/feeder-facts.json"),
        rules: "deploy/feeder/house-rules.md".into(),
        repo: std::env::current_dir().map_err(|_| "cwd unavailable")?,
        proc: "/proc".into(),
        open_psi: capacity::open_psi,
        clock: || chrono::Utc::now().timestamp(),
        cpu_count: || std::thread::available_parallelism().map(std::num::NonZeroUsize::get),
        disk_usage: pg_worker_core::disk_runtime::disk_usage,
        local_quota: super::adapters::quota_snapshots,
    };
    let mut once = false;
    let mut explicit_facts = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--once" => once = true,
            "--dry-run" => o.dry = true,
            "--readback" => o.readback = true,
            "--live-facts" => o.live = true,
            "--policy" | "--facts" | "--house-rules" | "--repo" => {
                let value = PathBuf::from(args.next().ok_or("option requires a path")?);
                match arg.as_str() { "--policy" => o.policy=value, "--facts" => { o.facts=value; explicit_facts = true; },
                    "--house-rules" => o.rules=value, _ => o.repo=value }
            }
            _ => return Err("usage: plangraph feed --once [--dry-run | --readback] [--live-facts | --facts PATH] [--policy PATH] [--house-rules PATH] [--repo PATH]".into()),
        }
    }
    if !once {
        return Err("feed requires --once; use the systemd timer for repetition".into());
    }
    if o.live && explicit_facts {
        return Err("--live-facts and --facts are mutually exclusive".into());
    }
    if !o.repo.is_absolute() {
        return Err("repo must be an absolute checkout path".into());
    }
    o.dry |= o.readback;
    Ok(o)
}

/// Load the configured feeder policy for both launches and manual proposals.
pub(super) fn load_policy(path: &Path) -> Result<Policy, String> {
    toml::from_str(&fs::read_to_string(path).map_err(|_| "policy unreadable")?)
        .map_err(|_| "invalid policy".into())
}

fn decision(home: &Path, env: &Env, o: &Options, state: &Path) -> Result<Value, String> {
    let off = feeder_off(home);
    let mut policy = load_policy(&o.policy)?;
    if !o.repo.is_absolute() {
        return Err("repo must be an absolute checkout path".into());
    }
    let local = sources::registry_policy(home, &mut policy)?;
    let keeper = Keeper { env };
    let ready = super::form::ready(&keeper)?;
    validate_ready(&ready)?;
    let running = sources::runs(env, &o.repo, &ready, state, home, o.dry || off)?;
    let (admitted, no_spec) = super::with_spec_write_sets(&ready, &o.repo);
    let mut row = decide(
        home,
        env,
        o,
        state,
        policy,
        local.as_deref(),
        off,
        &admitted,
        &running,
        Some(&keeper),
    )?;
    if !no_spec.is_empty() {
        let mut skipped = row["skipped"].as_array().cloned().unwrap_or_default();
        skipped.extend(no_spec);
        row["skipped"] = json!(skipped);
    }
    Ok(row)
}

/// The capacity line of a live decision: why this host admits or refuses. `load1` is null and
/// `load_paced` false when the host reports no load; `writer_limit` is null for a host the
/// policy does not list.
fn capacity_line(
    facts: &HostFacts,
    free_ram_bytes: u64,
    policy: &Policy,
    measured: capacity::Measured,
    budget: &capacity::Budget,
) -> Value {
    let cpu = measured.cpu;
    let pressure_source = match (cpu.psi, facts.cpu_pressure_avg300) {
        (false, _) => "load_fallback",
        (true, Some(_)) => "psi",
        (true, None) => "psi_unreadable",
    };
    json!({
        "host":facts.host, "cpus":cpu.cpus, "load1":cpu.load1, "running_writers":facts.running_writers,
        "free_ram_bytes":free_ram_bytes, "ram_floor_bytes":policy.ram_floor_bytes,
        "wsl_free_ram_bytes":measured.wsl_free_ram_bytes,
        "windows_free_ram_bytes":measured.windows.map(|windows| windows.free_bytes),
        "windows_ram_source":measured.windows.map(|windows| windows.source),
        "windows_ram_floor_bytes":measured.windows.map(|_| policy.windows_ram_floor_bytes),
        "ram_per_writer_bytes":policy.ram_per_run_bytes,
        "slots_by_ram":budget.slots_by_ram, "new_writers_allowed":budget.new_writers_allowed,
        "load_paced":budget.load_paced, "writer_limit":budget.limit,
        "cpu_pressure_avg300":facts.cpu_pressure_avg300,
        "cpu_pressure_max_percent":policy.cpu_pressure_max_percent,
        "cpu_pressure_source":pressure_source,
        "free_disk_bytes":facts.free_disk_bytes,
        "quota_remaining_percent":facts.quota_remaining_percent, "observed_at":facts.observed_at,
    })
}

/// Everything after the keeper and run reads. `--live-facts` derives the writer limit from the
/// RAM budget of a live sample; `--facts` keeps the limit the policy lists. Both refuse a host
/// the policy does not list by name, in `admit`.
#[allow(clippy::too_many_arguments)]
fn decide(
    home: &Path,
    env: &Env,
    o: &Options,
    state: &Path,
    mut policy: Policy,
    local: Option<&str>,
    off: bool,
    ready: &Value,
    running: &[Run],
    keeper: Option<&dyn Transport>,
) -> Result<Value, String> {
    let eligible = pick(ready, running, &policy).is_some();
    let host = sources::host_override(env).or(local);
    let now = (o.clock)();
    let (sample, measured, windows_error) = if o.live {
        let host = host.ok_or("live capacity requires a configured host name")?;
        let disk_root = state.ancestors().find(|path| path.is_dir()).unwrap_or(home);
        let (sample, measured, error) =
            capacity::sample(host, disk_root, env, o, &policy, state, now)?;
        (sample, Some(measured), error)
    } else {
        let sample = serde_json::from_value(sources::read_json(&o.facts)?)
            .map_err(|_| "invalid host facts")?;
        (sample, None, None)
    };
    let (outcome, windows) = sources::facts(
        env,
        &o.repo,
        sample,
        running,
        home,
        &policy,
        local,
        now,
        off,
        o.local_quota,
    )?;
    let (mut facts, stale_quota) = match outcome {
        sources::FactsOutcome::Ready(facts) => (facts, None),
        sources::FactsOutcome::QuotaStale { reason, facts } => (facts, Some(reason)),
    };
    let kill_switch_ignored = o.readback && facts.kill_switch;
    if o.readback {
        facts.kill_switch = false;
    }
    if let Some(keeper) = keeper {
        facts.fleet = attempts::read(keeper, &facts.host, &policy, now);
        check_work()?;
    }
    let measurement = if let Some(measured) = measured {
        let free_ram_bytes = facts.free_ram_bytes;
        let budget = capacity::apply(&mut facts, &mut policy, measured.cpu)?;
        Some(capacity_line(
            &facts,
            free_ram_bytes,
            &policy,
            measured,
            &budget,
        ))
    } else {
        None
    };
    let windows_error = windows_error.as_deref().filter(|_| o.readback);
    let mut reasons = refusals_with_ram(&facts, &policy, stale_quota.as_deref(), windows_error);
    if o.readback {
        if let Some(keeper) = keeper {
            match keeper.call("whoami?fmt=json", None) {
                Ok(principal) => {
                    let role = principal["role"].as_str().unwrap_or("unknown");
                    let name = principal["name"].as_str().unwrap_or("unknown");
                    if !matches!(role, "l1" | "worker") {
                        reasons.push(format!("keeper_principal:{name}:{role}"));
                    }
                }
                Err(error) => reasons.push(format!("keeper_principal_unavailable: {error}")),
            }
        }
    }
    check_work()?;
    let decorate = |mut row: Value| {
        if kill_switch_ignored {
            row["kill_switch_ignored"] = json!(true);
        }
        if let Some(measurement) = measurement {
            row["capacity"] = measurement;
        }
        // Every tick row names its host so the decision log line stands alone.
        row["host"] = json!(facts.host);
        if o.live && !o.dry && !off {
            let ready = || {
                let implementations = ready["items"].as_array().map_or(0, Vec::len);
                let reviews = keeper
                    .and_then(|keeper| keeper.call("snapshot?fmt=json", None).ok())
                    .map_or(0, |snapshot| super::pool::ready_reviews(&snapshot, running));
                implementations + reviews
            };
            let started = row["slots"].as_u64().unwrap_or(0);
            match super::pool::record_pace(state, &windows, running, ready, started, now) {
                Ok(Some(sample)) => row["codex_pool"] = sample,
                Ok(None) => {}
                Err(error) => row["codex_pool_sample_error"] = json!(error.kind().to_string()),
            }
        }
        row
    };
    if !eligible || !reasons.is_empty() {
        let reason = reasons.first().map_or("no_eligible_item", String::as_str);
        return Ok(decorate(json!({
            "decision":if eligible {"refused"} else {"idle"},"reason":reason,"refusals":reasons
        })));
    }
    let rules = fs::read_to_string(&o.rules).map_err(|_| "house rules unreadable")?;
    let reviews = home.join(".local/share/plangraph/handoffs/plan-order/reviews");
    let row = tick(
        ready,
        running,
        &facts,
        &policy,
        &rules,
        &o.repo.to_string_lossy(),
        &reviews.to_string_lossy(),
        o.dry,
        &mut Adapters {
            keeper: Keeper { env },
            env,
            repo: o.repo.clone(),
            state: state.into(),
            host: facts.host.clone(),
        },
    );
    Ok(decorate(row))
}

#[cfg(unix)]
fn lock(state: &Path) -> Result<File, String> {
    use std::os::fd::AsRawFd;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(state.join("feed.lock"))
        .map_err(|_| "cannot open feeder lock")?;
    // SAFETY: valid owned fd; flock is released when the File drops.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err("feeder_already_running".into());
    }
    Ok(file)
}
#[cfg(not(unix))]
fn lock(_: &Path) -> Result<File, String> {
    Err("feeder requires Unix locking".into())
}

fn append_event(state: &Path, row: &Value) -> std::io::Result<()> {
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(state.join("events.jsonl"))?
        .write_all(format!("{row}\n").as_bytes())
}

fn exit_code(row: &Value) -> i32 {
    if row["error"] == true {
        2
    } else {
        0
    }
}

fn raise_no_progress(row: &mut Value) {
    if row["error"] == true {
        row["finding"] = json!("no_progress");
    }
}

pub fn run(home: &Path, env: &Env, args: &[String]) -> i32 {
    let start = Instant::now();
    let _deadline = Deadlines {
        work: start + Duration::from_secs(TICK_WORK_SECS),
        launch: start + Duration::from_secs(TICK_LAUNCH_SECS),
        hard: start + Duration::from_secs(TICK_DEADLINE_SECS),
    }
    .install();
    let o = match options(home, args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let state = home.join(".local/state/plangraph/feeder");
    let mut held_lock = None;
    let result = (|| {
        if !o.dry {
            fs::create_dir_all(&state).map_err(|_| "cannot create feeder state")?;
            held_lock = Some(lock(&state)?);
        }
        decision(home, env, &o, &state)
    })();
    let (mut row, code) = match result {
        Ok(row) => {
            let code = exit_code(&row);
            (row, code)
        }
        Err(e) if feeder_off(home) => super::kill_switch::refusal(e),
        Err(e) => {
            let reasons = if check_work().is_err() {
                &[DEADLINE][..]
            } else {
                &[]
            };
            (
                json!({"decision":"refused","reason":e,"error":true,"refusals":reasons}),
                2,
            )
        }
    };
    raise_no_progress(&mut row);
    if row["host"]
        .as_str()
        .is_none_or(|host| host.trim().is_empty())
    {
        // Registry lookup is best-effort here so it cannot replace the tick's original error.
        let host = sources::host_override(env).map(str::to_owned).or_else(|| {
            sources::registry_policy(home, &mut Policy::default())
                .ok()
                .flatten()
        });
        row["host"] = json!(host.as_deref().unwrap_or("unknown"));
    }
    row["at"] = json!(chrono::Utc::now().to_rfc3339());
    row["dry_run"] = json!(o.dry);
    if !o.dry {
        let log = append_event(&state, &row);
        if log.is_err() {
            eprintln!("cannot append feeder event");
            println!("{row}");
            return 2;
        }
    }
    println!("{row}");
    code
}

#[cfg(all(test, unix))]
mod deadline_tests;
#[cfg(test)]
mod live_tests;
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn error_flag_always_raises_no_progress_finding_even_for_routine_reasons() {
        let mut row =
            json!({"decision":"refused","reason":"ram","finding":"routine_refusal","error":true});
        raise_no_progress(&mut row);
        assert_eq!(row["finding"], "no_progress");
        assert_eq!(exit_code(&row), 2);
    }

    #[test]
    fn routine_admission_refusals_are_healthy_unit_exits() {
        for reason in [
            "max_writers",
            "ram",
            "disk",
            "provider_quota",
            "kill_switch",
        ] {
            assert_eq!(exit_code(&json!({"decision":"refused","reason":reason})), 0);
        }
        assert_eq!(
            exit_code(&json!({"decision":"refused","reason":"keeper unavailable","error":true})),
            2
        );
    }
    #[test]
    #[cfg(unix)]
    fn lock_excludes_concurrent_ticks_then_reopens() {
        const CHILD: &str = "PG_FEEDER_LOCK_TEST_CHILD";
        const RAN: &str = "feeder lock checks ran";
        if std::env::var_os(CHILD).is_some() {
            let d = tempfile::tempdir().unwrap();
            let first = lock(d.path()).unwrap();
            assert!(lock(d.path()).is_err());
            drop(first);
            assert!(lock(d.path()).is_ok());
            println!("{RAN}");
            return;
        }
        // A child that another test forks while the lock file is open keeps its flock until it
        // execs, so the reacquire check runs alone in a fresh single-threaded process of this
        // test binary, where no other test can fork.
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "feeder::runtime::tests::lock_excludes_concurrent_ticks_then_reopens",
                "--test-threads=1",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && stdout.contains(RAN), "{stdout}");
    }
    #[test]
    fn concurrent_events_remain_independent_json_lines() {
        let d = tempfile::tempdir().unwrap();
        std::thread::scope(|scope| {
            for writer in 0..8 {
                let path = d.path();
                scope.spawn(move|| {
                for n in 0..16 {append_event(path,&json!({"decision":"refused","writer":writer,"n":n,"reason":"x".repeat(2048)})).unwrap();}
            });
            }
        });
        let text = fs::read_to_string(d.path().join("events.jsonl")).unwrap();
        let rows: Vec<Value> = text
            .lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect();
        assert_eq!(rows.len(), 128);
        let unique: std::collections::BTreeSet<_> = rows
            .iter()
            .map(|v| (v["writer"].as_u64().unwrap(), v["n"].as_u64().unwrap()))
            .collect();
        assert_eq!(unique.len(), 128);
    }
    #[test]
    fn relative_repo_is_refused_before_any_read_or_claim() {
        let d = tempfile::tempdir().unwrap();
        let error = options(
            d.path(),
            &[
                "--once".into(),
                "--dry-run".into(),
                "--repo".into(),
                "relative".into(),
            ],
        )
        .unwrap_err();
        assert!(error.contains("absolute"));
    }
}
