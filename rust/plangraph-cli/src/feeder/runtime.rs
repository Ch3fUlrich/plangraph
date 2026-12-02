//! Thin I/O adapter. No selection logic belongs here; these calls can become activities.
use super::adapters::{Adapters, Env, Keeper, Transport};
use super::*;
use super::{capacity, sources};
use std::cell::Cell;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub(super) const DEADLINE: &str = "tick_deadline";
#[derive(Clone, Copy)]
pub(super) struct Deadlines {
    pub work: Instant,
    pub launch: Instant,
    pub hard: Instant,
}
thread_local! { static DEADLINES: Cell<Option<Deadlines>> = const { Cell::new(None) }; }
pub(super) struct DeadlineGuard(Option<Deadlines>);
impl Drop for DeadlineGuard {
    fn drop(&mut self) {
        DEADLINES.set(self.0);
    }
}
impl Deadlines {
    pub fn install(self) -> DeadlineGuard {
        DeadlineGuard(DEADLINES.replace(Some(self)))
    }
}
pub(super) fn deadlines() -> Option<Deadlines> {
    DEADLINES.get()
}
pub(super) fn work_deadline() -> Option<Instant> {
    deadlines().map(|d| d.work)
}
#[derive(Debug)]
pub(super) struct WorkExpired;
impl From<WorkExpired> for String {
    fn from(_: WorkExpired) -> Self {
        DEADLINE.into()
    }
}
pub(super) fn check_work() -> Result<(), WorkExpired> {
    if work_deadline().is_some_and(|end| Instant::now() >= end) {
        Err(WorkExpired)
    } else {
        Ok(())
    }
}
pub(super) fn release_until(hard: Instant, now: Instant, pending: u32) -> Instant {
    now + (hard.saturating_duration_since(now) / pending.max(1)).min(Duration::from_secs(20))
}
pub(crate) fn request_limit(deadline: Instant, now: Instant, cap_secs: u32) -> Option<u32> {
    let remaining = deadline.saturating_duration_since(now);
    let seconds = remaining
        .as_secs()
        .saturating_add(u64::from(remaining.subsec_nanos() > 0));
    (seconds > 0).then(|| seconds.min(u64::from(cap_secs)) as u32)
}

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

fn decision(home: &Path, env: &Env, o: &Options, state: &Path) -> Result<Value, String> {
    let mut policy: Policy =
        toml::from_str(&fs::read_to_string(&o.policy).map_err(|_| "policy unreadable")?)
            .map_err(|_| "invalid policy")?;
    if !o.repo.is_absolute() {
        return Err("repo must be an absolute checkout path".into());
    }
    let local = sources::registry_policy(home, &mut policy)?;
    let keeper = Keeper { env };
    let ready = keeper.call("ready?fmt=json&all=1&agent=1&project=plangraph", None)?;
    validate_ready(&ready)?;
    let running = sources::runs(env, &o.repo, &ready, state, home, o.dry)?;
    let (admitted, no_spec) = super::with_spec_write_sets(&ready, &o.repo);
    let mut row = decide(
        home,
        env,
        o,
        state,
        policy,
        local.as_deref(),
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
    ready: &Value,
    running: &[Run],
    keeper: Option<&dyn Transport>,
) -> Result<Value, String> {
    let eligible = pick(ready, running, &policy).is_some();
    let host = env.get("PLANGRAPH_HOST_NAME").map(String::as_str).or(local);
    let now = (o.clock)();
    let (sample, measured, windows_error) = if o.live {
        let host = host
            .filter(|host| !host.trim().is_empty())
            .ok_or("live capacity requires a configured host name")?;
        let disk_root = state.ancestors().find(|path| path.is_dir()).unwrap_or(home);
        let (sample, measured, error) =
            capacity::sample(host, disk_root, env, o, &policy, state, now)?;
        (sample, Some(measured), error)
    } else {
        let sample = serde_json::from_value(sources::read_json(&o.facts)?)
            .map_err(|_| "invalid host facts")?;
        (sample, None, None)
    };
    let (mut facts, stale_quota) = match sources::facts(
        env,
        &o.repo,
        sample,
        running,
        home,
        &policy,
        local,
        now,
        o.local_quota,
    )? {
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

#[cfg(test)]
mod live_tests;

#[cfg(test)]
mod tests {
    use super::*;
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
    #[cfg(unix)]
    fn recorded_seed_release(log: &str) -> bool {
        serde_json::from_str::<Value>(log)
            .is_ok_and(|request| request == json!({"key":"plangraph:AAA-1","epoch":1}))
    }

    #[cfg(unix)]
    #[test]
    fn release_record_requires_one_request_for_the_seed_epoch() {
        let valid = "{\"key\":\"plangraph:AAA-1\",\"epoch\":1}\n";
        assert!(recorded_seed_release(valid));
        assert!(!recorded_seed_release(&format!("{valid}{valid}")));
        assert!(!recorded_seed_release(&valid.replace("AAA-1", "AAA-2")));
        assert!(!recorded_seed_release(
            &valid.replace(r#""epoch":1"#, r#""epoch":2"#)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn deadline_compensates_before_launch_and_retains_after_spawn() {
        use pg_worker_core::executable_test_support::write_private_executable;

        for scenario in [
            "claim",
            "launch",
            "between",
            "next_claim",
            "fair",
            "malformed",
        ] {
            let d = tempfile::tempdir().unwrap();
            let at = |name: &str| d.path().join(name);
            let script = |name: &str, body: &str| {
                write_private_executable(at(name), format!("#!/bin/sh\n{body}"));
            };
            script(
                "curl",
                r#"
    previous= data= verb=
    for arg do
      if [ "$previous" = --data ]; then data=$arg; fi
      case "$arg" in http://fixture.invalid/v1/*) verb=${arg##*/} ;; esac
      previous=$arg
    done
    printf '%s\n' "$verb" >> "$FIXTURE/calls" || exit 1
    case "$verb" in
      'snapshot?fmt=json')
        [ -z "$data" ] || exit 1
        if [ "$SCENARIO" = fair ] && [ -f "$FIXTURE/held-6" ]; then
          printf '202\n' > "$FIXTURE/held-2"
          /bin/sleep 8
        fi
        printf '{"items":[]}\n200' ;;
      'claim?fmt=json'|'release?fmt=json')
        action=${verb%%\?*}
        for expected in "$FIXTURE/$action"-*; do
          IFS= read -r body < "$expected" || exit 1
          [ "$body" = "$data" ] || continue
          epoch=${expected##*-}
          held="$FIXTURE/held-$epoch"
          if [ "$action" = claim ]; then
            if [ "$epoch" = 2 ] && { [ "$SCENARIO" = claim ] || [ "$SCENARIO" = next_claim ]; }; then /bin/sleep 8; fi
            printf '%s\n' "$epoch" > "$held" || exit 1
            printf '{"epoch":%s}\n200' "$epoch"
          else
            printf '%s\n' "$data" >> "$FIXTURE/released" || exit 1
            IFS= read -r current < "$held" || exit 1
            if [ "$current" != "$epoch" ]; then
              printf '{"error":"epoch_stale"}\n409'
              exit 0
            fi
            if [ "$SCENARIO" = fair ] && { [ "$epoch" = 1 ] || [ "$epoch" = 6 ]; }; then /bin/sleep 8; fi
            /bin/rm "$held" || exit 1
            printf '{}\n200'
          fi
          exit 0
        done
        exit 1 ;;
      *) exit 1 ;;
    esac
    "#,
            );
            script(
                "python3",
                r#"
    [ "$1:$2:$3" = "-m:plangraph.spawner.cli:spawn" ] || exit 1
    printf 'launch\n' >> "$FIXTURE/calls" || exit 1
    case "$SCENARIO" in
      launch) /bin/sleep 8; exit 1 ;;
      malformed) printf 'truncated receipt'; exit 0 ;;
      between) /bin/sleep 1.2 ;;
      fair|next_claim) ;;
      *) exit 1 ;;
    esac
    printf '%131072s{"status":"running","run_id":"fixture-run"}' ''
    "#,
            );
            fs::write(at("token"), "fixture-token").unwrap();
            let env = Env::from([
                ("PATH".into(), d.path().display().to_string()),
                ("SCENARIO".into(), scenario.into()),
                ("FIXTURE".into(), d.path().display().to_string()),
                ("PG_URL".into(), "http://fixture.invalid".into()),
                ("PG_TOKEN_FILE".into(), at("token").display().to_string()),
            ]);
            let mut launch = Adapters {
                keeper: Keeper { env: &env },
                env: &env,
                repo: d.path().into(),
                state: d.path().into(),
                host: "dell".into(),
            };
            let facts: HostFacts = serde_json::from_value(json!({
                "host":"dell","free_ram_bytes":12000000000u64,"free_disk_bytes":20000000000u64,
                "quota_remaining_percent":80,"observed_at":1000,"now":1000
            }))
            .unwrap();
            let fair = scenario == "fair";
            let mut policy = Policy::default();
            let count = if fair || scenario == "launch" {
                policy.batch_max_items
            } else {
                2
            };
            assert_eq!(Policy::default().batch_max_items, 6);
            let mut items = Vec::new();
            let mut originals = Vec::new();
            for epoch in (1..=count).chain(fair.then_some(99)) {
                let key = match (scenario, epoch) {
                    ("next_claim", 2) => "plangraph:BBB-2".into(),
                    (_, 99) => "plangraph:PRE-1".into(),
                    _ => format!("plangraph:AAA-{epoch}"),
                };
                items.push(json!({"key":key,"state":"open","priority":if epoch == 99 {99} else {10 - epoch as i64},
                    "files":[format!("src/{epoch}.rs")]}));
                let request = json!({"key":key,"epoch":epoch});
                fs::write(
                    at(&format!("claim-{epoch}")),
                    format!("{}\n", json!({"key":key})),
                )
                .unwrap();
                fs::write(at(&format!("release-{epoch}")), format!("{request}\n")).unwrap();
                if epoch != 99 {
                    originals.push(request);
                }
            }
            if scenario == "next_claim" {
                policy.batch_max_items = 1;
            }
            let now = Instant::now();
            let hard = now + Duration::from_secs(4);
            let _guard = Deadlines {
                work: now + Duration::from_secs(1),
                launch: now + Duration::from_secs(2),
                hard,
            }
            .install();
            let repo = d.path().to_string_lossy();
            let row = tick(
                &json!({"items":items}),
                &[],
                &facts,
                &policy,
                "rules",
                &repo,
                &repo,
                false,
                &mut launch,
            );
            let calls = fs::read_to_string(at("calls")).unwrap();
            let launch_count = calls.lines().filter(|line| *line == "launch").count();
            assert_eq!(launch_count, usize::from(scenario != "claim"), "{row}");
            if matches!(scenario, "between" | "next_claim" | "fair") {
                assert_eq!(row["decision"], "spawned", "{row}");
                assert_eq!(row["started"][0]["run"]["run_id"], "fixture-run", "{row}");
                assert_eq!(row["slots"], 1, "{row}");
                if scenario != "between" {
                    assert!(
                        row["stopped"].as_str().unwrap().contains("tick_deadline"),
                        "{row}"
                    );
                }
            } else {
                assert_eq!(row["decision"], "refused", "{row}");
                assert_eq!(row["error"], true, "{row}");
                let reason = row["reason"].as_str().unwrap();
                assert!(
                    reason.contains(if scenario == "malformed" {
                        "without a JSON run receipt"
                    } else {
                        "tick_deadline"
                    }),
                    "{row}"
                );
                if scenario != "claim" {
                    assert!(reason.contains("claims retained"), "{row}");
                    for epoch in 1..=count {
                        assert_eq!(
                            fs::read_to_string(at(&format!("held-{epoch}")))
                                .unwrap()
                                .trim(),
                            epoch.to_string()
                        );
                    }
                }
            }
            if fair {
                assert_eq!(row["started"][0]["item_key"], "plangraph:PRE-1");
                let records: Vec<Value> = fs::read_to_string(at("released"))
                    .unwrap()
                    .lines()
                    .map(|line| serde_json::from_str(line).unwrap())
                    .collect();
                assert_eq!(records, originals);
                assert_eq!(fs::read_to_string(at("held-2")).unwrap(), "202\n");
                for epoch in 3..=5 {
                    assert!(!at(&format!("held-{epoch}")).exists());
                }
                assert!(at("held-99").is_file());
                append_event(d.path(), &row).unwrap();
                let event: Value =
                    serde_json::from_str(&fs::read_to_string(at("events.jsonl")).unwrap()).unwrap();
                for (epoch, error) in [
                    (1, "tick_deadline"),
                    (2, "item_refused:epoch_stale"),
                    (6, "tick_deadline"),
                ] {
                    assert!(event["skipped"].as_array().unwrap().contains(&json!({
                        "item_key":format!("plangraph:AAA-{epoch}"),"reason":format!("release failed: {error}")
                    })), "{event}");
                }
                for epoch in [1, 6] {
                    assert_eq!(
                        fs::read_to_string(at(&format!("held-{epoch}")))
                            .unwrap()
                            .trim(),
                        epoch.to_string()
                    );
                }
                assert!(Instant::now() >= hard);
                assert_eq!(
                    launch.release("plangraph:AAA-6", 6).unwrap_err(),
                    "tick_deadline"
                );
                assert_eq!(
                    launch
                        .start_with_ownership(&json!({}), "rules", &BTreeMap::new())
                        .unwrap_err(),
                    ("tick_deadline".into(), false)
                );
                assert_eq!(fs::read_to_string(at("calls")).unwrap(), calls);
            } else if scenario == "claim" {
                let releases = fs::read_to_string(at("released")).unwrap();
                assert!(recorded_seed_release(&releases), "{releases:?}");
            } else {
                assert!(!at("released").exists());
            }
        }
    }
}
