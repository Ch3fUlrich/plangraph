//! Plan and run bounded local checks for the checkout.
#[path = "fast_check_red.rs"]
pub(crate) mod red;
#[path = "fast_check_replay.rs"]
pub(crate) mod replay;
#[path = "fast_check_retry.rs"]
mod retry;
use pg_worker_core::cargo_build_target::PIN_ENV;
use pg_worker_core::fast_check_stamp as stamp;
use stamp::Check;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

pub(super) type Result<T> = std::result::Result<T, String>;
const WALL_BUDGET: Duration = Duration::from_secs(300);

#[path = "fast_check_compile_baseline.rs"]
mod compile_baseline;
#[path = "fast_check_fleet.rs"]
pub mod fleet;
#[path = "fast_check_full.rs"]
mod full;
#[path = "fast_check_gate.rs"]
mod gate;
#[path = "fast_check_lane_gate.rs"]
mod lane_gate;
#[path = "fast_check_nextest.rs"]
mod nextest;
#[path = "fast_check_worktree.rs"]
mod owned;
#[path = "fast_check_python.rs"]
mod python;
#[path = "fast_check_readiness.rs"]
mod readiness;
#[path = "fast_check_selector.rs"]
mod selector;
#[path = "fast_check_snapshot.rs"]
mod snapshot;
#[path = "fast_check_target.rs"]
mod target;
use target::{
    jail_binary, resolve_cargo_target, resolve_placement, run_step, Held, LEASED_SLOT_ENV,
    POOL_BUSY,
};

#[cfg(test)]
#[path = "fast_checks_busy_tests.rs"]
mod busy_tests;

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use super::*;
    use pg_worker_core::{git::{git, git_bytes, git_env, git_stdin}, worktree::fast_check_stamp};
    const OVER_690: &str = "budget overrun wall_ns=690000000000 limit_s=300\n";
    const OVER_453: &str = "budget overrun wall_ns=453000000000 limit_s=300\n";
    fn note(root: &Path, tree: &str) -> String {
        let args = ["-c", "i18n.commitEncoding=utf-8", "commit-tree", tree, "-m", "fast-checks receipt"];
        let identity = [
            ("GIT_AUTHOR_NAME", "plangraph"), ("GIT_AUTHOR_EMAIL", "plangraph@localhost"),
            ("GIT_COMMITTER_NAME", "plangraph"), ("GIT_COMMITTER_EMAIL", "plangraph@localhost"),
        ];
        git_env(root, &args, &identity).unwrap()
    }
    pub(super) fn repo() -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init"]).unwrap();
        let head = note(dir.path(), &git(dir.path(), &["write-tree"]).unwrap());
        (dir, head)
    }
    fn check(root: &Path, head: &str, wall: u64, rc: i32, budget: &str) {
        let path = root.join("results");
        let rows = [Check { label: "affected-tests".into(), rc, seconds: 1.25 }];
        let failures = (rc != 0).then(|| rows[0].label.clone());
        let result = finish(Duration::from_secs(wall), &rows, failures.as_slice(), Some(&path));
        assert_eq!(result.as_ref().err().map(String::as_str), (rc != 0).then_some("failed: affected-tests"));
        let steps = format!("check affected-tests rc={rc} wall=1.250\n{budget}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), steps);
        assert_eq!(owned::settle(root, head, None, &path, owned::fixture_status(result.is_ok())).is_ok(), rc == 0);
        let text = format!("head {head}\nresult {}\n{steps}", if rc == 0 { "green" } else { "red" });
        assert_eq!(std::fs::read_to_string(fast_check_stamp(root, head).unwrap()).unwrap(), text);
        let tip = stamp::local_receipt_ref(head);
        assert_eq!(git_bytes(root, &["show", &format!("{tip}:{head}")]).unwrap(), text.as_bytes());
        assert_eq!(stamp::green(root, head), rc == 0);
        assert_eq!(stamp::notes_commit_green(root, &tip, Some(head)).is_ok(), rc == 0);
    }
    macro_rules! cases {
        ($($name:ident: $rc:literal, $($wall:literal => $budget:expr),+;)+) => {$(
            #[test]
            fn $name() { let (dir, head) = repo(); $(check(dir.path(), &head, $wall, $rc, $budget);)+ }
        )+};
    }
    cases! {
        green_over_budget_publishes_green_receipt_with_overrun: 0, 690 => OVER_690;
        failed_over_budget_has_no_green_receipt: 7, 453 => OVER_453;
        failed_under_budget_has_no_green_receipt: 7, 24 => "";
        green_under_budget_keeps_receipt_format: 0, 24 => "", 300 => "";
        overrun_rerun_replaces_head_report: 0, 453 => OVER_453, 490 => "budget overrun wall_ns=490000000000 limit_s=300\n";
    }
    #[test]
    fn notes_validators_accept_only_canonical_overrun() {
        let (dir, head) = repo();
        let root = dir.path();
        check(root, &head, 690, 0, OVER_690);
        let tip = stamp::local_receipt_ref(&head);
        assert!(stamp::notes_commit_green(root, &tip, None).is_ok());
        assert!(stamp::notes_commit_green(root, &tip, Some(&"b".repeat(40))).is_err());
        for tail in ["".into(), "budget overrun\n".into(), OVER_690.repeat(2),
            OVER_690.replace("690", "300"), OVER_690.replace("690", "299"),
            OVER_690.replace("300\n", "300 \n")] {
            let text = format!("head {head}\nresult green\ncheck fmt rc=0 wall=1.000\n{tail}");
            let blob = git_stdin(root, &["hash-object", "-w", "--stdin"], &text).unwrap();
            let tree = git_stdin(root, &["mktree"], &format!("100644 blob {blob}\t{head}\n")).unwrap();
            assert_eq!(stamp::text_is_green(&text, &head), tail.is_empty(), "{tail:?}");
            assert_eq!(stamp::notes_commit_green(root, &note(root, &tree), None).is_ok(), tail.is_empty());
        }
    }
}

#[derive(Debug)]
struct Step {
    label: String,
    args: Vec<String>,
}
impl Step {
    /// Test steps may continue after another test fails.
    fn is_test(&self) -> bool {
        self.label.ends_with("/test")
            || matches!(self.label.as_str(), "affected-tests" | "rust-test-env")
    }
}
fn step(label: &str, args: &[&str]) -> Step {
    Step {
        label: label.into(),
        args: args.iter().map(|s| (*s).into()).collect(),
    }
}
fn output(root: &Path, args: &[String]) -> Result<String> {
    let result = Command::new(&args[0])
        .args(&args[1..])
        .current_dir(root)
        .env_remove("GITHUB_OUTPUT")
        .output()
        .map_err(|e| e.to_string())?;
    if !result.status.success() {
        return Err(format!(
            "{}: {}",
            args.join(" "),
            String::from_utf8_lossy(&result.stderr)
        ));
    }
    String::from_utf8(result.stdout).map_err(|e| e.to_string())
}
pub fn run(args: &[String]) -> i32 {
    let result = execute(args);
    let code = exit_code(&result);
    if let Err(error) = result {
        // Keep the busy summary last, after the timeout snapshot of the holders.
        if let Some((summary, holders)) =
            error.split_once('\n').filter(|_| code == stamp::BUSY_EXIT)
        {
            eprintln!("{holders}\nfast-checks: {summary}");
        } else {
            eprintln!("fast-checks: {error}");
        }
    }
    code
}

fn exit_code(result: &Result<()>) -> i32 {
    match result {
        Ok(()) => 0,
        Err(error) if error.starts_with(POOL_BUSY) => stamp::BUSY_EXIT,
        Err(error) if error.starts_with(stamp::HOST_BUSY) => stamp::HOST_BUSY_EXIT,
        Err(_) => 1,
    }
}

/// Run the requested fast-check mode and record its outcome.
fn execute(args: &[String]) -> Result<()> {
    if args
        .first()
        .is_some_and(|action| matches!(action.as_str(), "--record-full" | "--verify-full"))
    {
        return full::run(&args[0], &args[1..]);
    }
    if args.first().map(String::as_str) == Some("--dispatch") {
        return fleet::run(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("--require-merge-candidate") {
        return lane_gate::require_candidate(Path::new("."), &args[1..]);
    }
    if args.first().map(String::as_str) == Some("--receipt-ref") {
        // The pre-push hook asks which receipt ref belongs to a lane ref: one mapping, in one place.
        let target = args.get(1).ok_or("--receipt-ref requires a ref")?;
        println!("{}", stamp::receipt_ref_for(target));
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("--push-lane") {
        let [_, head, lane] = args else {
            return Err("--push-lane requires a full head object ID and a lane ref".into());
        };
        if !stamp::is_lane_target(lane) {
            return Err(format!("expected a full lane ref, got {lane}"));
        }
        let repo = Path::new(".");
        return stamp::push_with_receipt(repo, head, lane, |args| {
            pg_worker_core::git::git(repo, args).map_err(|err| err.to_string())
        });
    }
    if args.first().map(String::as_str) == Some("--check-notes") {
        // The pre-push hook asks this of every receipt ref a push would publish.
        let commit = args.get(1).ok_or("--check-notes requires a commit")?;
        return stamp::notes_commit_green(Path::new("."), commit, None);
    }
    if args.first().map(String::as_str) == Some("--stamp-green") {
        // The push gate asks this of a lane head: exit 0 only for a green receipt of exactly that head.
        let head = args.get(1).ok_or("--stamp-green requires a head sha")?;
        if args.get(2).map(String::as_str) == Some("--notes-commit") {
            // Validate the literal receipt commit supplied by the pre-push gate.
            let commit = args.get(3).ok_or("--notes-commit requires a commit")?;
            return stamp::notes_commit_green(Path::new("."), commit, Some(head));
        }
        if args.get(2).map(String::as_str) == Some("--fetch-lane") {
            let lane = args.get(3).ok_or("--fetch-lane requires a lane ref")?;
            return stamp::fetch_lane_receipt(Path::new("."), head, lane);
        }
        return if stamp::green(Path::new("."), head) {
            Ok(())
        } else {
            Err(format!("no green fast-checks stamp for {head}"))
        };
    }
    if matches!(args, [flag] if flag == "--check-capacity") {
        let refusal = fleet::check_capacity(Path::new(".")).err();
        println!(
            "{}",
            serde_json::to_string(&refusal).map_err(|error| error.to_string())?
        );
        return Ok(());
    }
    if let [flag, head] = args {
        if flag == "--export-stamp" {
            let path = pg_worker_core::worktree::fast_check_stamp(Path::new("."), head)
                .map_err(|error| error.to_string())?;
            let text = std::fs::read_to_string(path).map_err(|error| error.to_string())?;
            if !stamp::text_is_green(&text, head) {
                return Err(format!("no green fast-checks stamp for {head}"));
            }
            println!(
                "PG_FAST_CHECK_RECEIPT {}",
                serde_json::to_string(&text).map_err(|error| error.to_string())?
            );
            return Ok(());
        }
    }
    let start = Instant::now();
    let root = PathBuf::from(
        output(
            Path::new("."),
            &["git".into(), "rev-parse".into(), "--show-toplevel".into()],
        )?
        .trim(),
    );
    let mut base = "origin/main".to_string();
    let mut dry = false;
    let mut owned = false;
    let mut train = false;
    let mut lane = false;
    let mut candidate = false;
    let mut rust_test_plan = false;
    let mut retry_unchanged = false;
    let mut retry_base = None;
    let mut files = None;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--plan" => dry = true,
            "--train" => train = true,
            "--lane" => lane = true,
            "--merge-candidate" => candidate = true,
            "--retry-unchanged" => retry_unchanged = true,
            "--retry-base" => {
                index += 1;
                retry_base = Some(args.get(index).ok_or("--retry-base requires a revision")?);
            }
            "--rust-test-plan" => rust_test_plan = true,
            "--owned-worktree" => owned = true,
            "--base" => {
                index += 1;
                base = args.get(index).ok_or("--base requires a revision")?.clone();
            }
            "--files" => {
                files = Some(args[index + 1..].to_vec());
                break;
            }
            flag => return Err(format!("unknown argument {flag}")),
        }
        index += 1;
    }
    if retry_base.is_some() && !retry_unchanged {
        return Err("--retry-base requires --retry-unchanged".into());
    }
    if (lane || candidate)
        && (lane && candidate || train || rust_test_plan || retry_unchanged || files.is_some())
    {
        return Err(
            "--lane and --merge-candidate each require a dedicated whole-workspace run".into(),
        );
    }
    if (lane || candidate) && !dry && !owned && std::env::var_os(owned::RESULTS_ENV).is_none() {
        return Err("--lane and --merge-candidate require --owned-worktree".into());
    }
    if rust_test_plan {
        if owned || train || files.is_some() {
            return Err("--rust-test-plan requires a real affected diff".into());
        }
        let (_, paths) = gate::inputs(&root, &base, None, true)?;
        return selector::print_rust_test_plan(&root, &paths);
    }
    if train {
        gate::require_train(&root)?;
    }
    if owned {
        if dry || files.is_some() {
            return Err("--owned-worktree checks the committed HEAD and cannot be used with --plan or --files".into());
        }
        let head = pg_worker_core::git::git(&root, &["rev-parse", "--verify", "HEAD"])
            .map_err(|error| error.to_string())?;
        if lane {
            return lane_gate::run_history(&root, args, &base, &head);
        }
        let merged = candidate
            .then(|| {
                use stamp::landing_gate::candidate::{tracking_main, Candidate};
                Candidate::merge(&root, &head, &tracking_main(&root)?)
            })
            .transpose()?;
        return owned::run_at(&root, args, &head, merged, None);
    }
    let (gate, paths) = if lane || candidate {
        (gate::Gate::Selector, Vec::new())
    } else {
        gate::inputs(&root, &base, files, dry)?
    };
    let gate::Plan {
        selection,
        mut steps,
        _scratch,
    } = if lane || candidate {
        gate::Plan {
            selection: String::new(),
            steps: if lane {
                lane_gate::steps()
            } else {
                lane_gate::candidate_steps()
            },
            _scratch: None,
        }
    } else {
        gate.plan(&root, &base, &paths, train)?
    };
    print!("{selection}");
    if dry {
        for step in steps {
            println!("{}: {}", step.label, step.args.join(" "));
        }
        return Ok(());
    }
    let retry_paths = retry_base
        .map(|base| gate::inputs(&root, base, None, true).map(|(_, paths)| paths))
        .transpose()?;
    let base_replay = if lane || candidate {
        None
    } else {
        replay::failed_check(&root, &base)
    };
    // Git's diff guard does not report CRLF consistently across core.whitespace settings.
    for path in &paths {
        if path.ends_with(".rs") {
            if let Ok(bytes) = std::fs::read(root.join(path)) {
                if bytes.windows(2).any(|pair| pair == b"\r\n") {
                    return Err(format!(
                        "CRLF in Rust input {path}; normalize to LF before testing"
                    ));
                }
            }
        }
    }
    let results = std::env::var_os(owned::RESULTS_ENV).map(PathBuf::from);
    let mut checks: Vec<_> = base_replay.into_iter().collect();
    let base_replay_failed = !checks.is_empty();
    if let Some(index) = steps.iter().position(|step| step.label == "file-size") {
        let step = steps.remove(index);
        let tick = Instant::now();
        let mut check = Command::new(&step.args[0]);
        check
            .args(&step.args[1..])
            .current_dir(&root)
            .env("FILESIZE_REQUIRE_BASE", &base);
        if results.is_some() {
            check.args(["--head", "HEAD"]);
        }
        let status = check
            .status()
            .map_err(|error| format!("file-size: {error}"))?;
        checks.push(stamp::Check {
            label: step.label.clone(),
            rc: status.code().unwrap_or(-1),
            seconds: tick.elapsed().as_secs_f64(),
        });
        if !status.success() {
            return finish(start.elapsed(), &checks, &[step.label], results.as_deref());
        }
    }
    let lease_started = Instant::now();
    let cargo = if matches!(gate, gate::Gate::Selector) {
        let pin = resolve_placement()?;
        let encoded = serde_json::to_string(&pin).map_err(|error| error.to_string())?;
        #[cfg(target_os = "linux")]
        let mount = pg_worker_core::cargo_cache::BuildMount::open(&pin)
            .map_err(|error| error.to_string())?;
        #[cfg(not(target_os = "linux"))]
        let mount = None;
        let head = pg_worker_core::git::git(&root, &["rev-parse", "HEAD"])
            .map_err(|error| error.to_string())?;
        let wait = target::configured_slot_wait(results.is_some())?;
        let inherited = std::env::var(owned::PREPARE_MILLIS)
            .ok()
            .and_then(|value| value.parse().ok())
            .map(Duration::from_millis);
        let deadline = lease_started
            + inherited
                .or(wait)
                .unwrap_or(readiness::DEFAULT_PREPARE_BUDGET);
        let report_lease = std::env::var_os(LEASED_SLOT_ENV).is_none();
        if report_lease {
            readiness::phase(
                "lease",
                "started",
                lease_started,
                None,
                None,
                serde_json::Value::Null,
            );
        }
        let target = match std::env::var_os(LEASED_SLOT_ENV) {
            Some(named) => Held::inherited(&pin.primary, Path::new(&named))?,
            None => Held::leased(resolve_cargo_target(
                &root,
                &pin.primary,
                &format!("fast-checks {}", &head[..12]),
                wait,
                &mount,
            )?),
        };
        if report_lease {
            readiness::phase(
                "lease",
                "completed",
                lease_started,
                Some(target::SlotRef::slot_index(&target)),
                None,
                serde_json::Value::Null,
            );
        }
        // Every step, the Python ones too, finds cargo on a host whose PATH lacks rustup's bin.
        let cargo_path = pg_worker_core::cargo_bin::child_path();
        Some((pin, encoded, mount, target, cargo_path, deadline))
    } else {
        None
    };
    let mut failures = Vec::new();
    let mut red_tests = Vec::new();
    let previous = if lane || candidate {
        Vec::new()
    } else {
        retry::previous_steps(&root)?
    };
    let mut python = None;
    if let Some((pin, encoded, _mount, target, cargo_path, deadline)) =
        cargo.as_ref().filter(|_| !candidate)
    {
        if let Some(index) = steps.iter().position(|step| step.label == nextest::LABEL) {
            let step = steps.remove(index);
            let tick = Instant::now();
            pin.revalidate().map_err(|error| error.to_string())?;
            let result = nextest::run(&root, &step, target, cargo_path.as_deref(), encoded);
            let seconds = tick.elapsed();
            println!("{} wall seconds: {:.3}", step.label, seconds.as_secs_f64());
            checks.push(Check {
                label: step.label.clone(),
                rc: i32::from(result.is_err()),
                seconds: seconds.as_secs_f64(),
            });
            if let Err(error) = result {
                eprintln!("{}: {error}", step.label);
                return finish(start.elapsed(), &checks, &[step.label], results.as_deref());
            }
        }
        for step in steps.iter().filter(|step| readiness::applies(step)) {
            let mut command = Command::new(&step.args[0]);
            replay::scrub_test_env(&mut command);
            command.current_dir(&root).args(&step.args[1..]);
            configure_cargo_check(&mut command, target, cargo_path.as_deref(), encoded, true);
            pin.revalidate().map_err(|error| error.to_string())?;
            let prepared = Instant::now();
            let output = readiness::prepare(&command, *deadline, target, &step.label)?;
            if !output.status.success() {
                compile_baseline::record(
                    &root,
                    &base,
                    &command,
                    &output.stdout,
                    target,
                    *deadline,
                    results.as_deref(),
                )?;
                let label = format!("{}/compile", step.label);
                return finish(
                    start.elapsed(),
                    &[stamp::Check {
                        label: label.clone(),
                        rc: output.status.code().unwrap_or(-1),
                        seconds: prepared.elapsed().as_secs_f64(),
                    }],
                    &[label],
                    results.as_deref(),
                );
            }
        }
    }
    let admission = cargo
        .as_ref()
        .filter(|_| !candidate)
        .map_or(Duration::ZERO, |_| lease_started.elapsed());
    let replay_policy = if matches!(gate, gate::Gate::Selector)
        && previous
            .iter()
            .any(|(_, step)| step.label == "affected-tests")
    {
        steps
            .iter()
            .position(|step| step.label == selector::PYTEST_POLICY_CLI)
            .map(|index| steps.remove(index))
            .or_else(|| selector::pytest_policy_step(&root))
    } else {
        None
    };
    let mut pytest_policy_cli = None;
    for (prior, step) in replay_policy
        .into_iter()
        .map(|step| (None, step))
        .chain(previous)
        .chain(steps.into_iter().map(|step| (None, step)))
    {
        let test = step.is_test();
        if !lane && prior.is_none() && !failures.is_empty() && !test {
            continue;
        }
        let tick = Instant::now();
        let program = if step.args[0] == "python3" && test {
            match python.get_or_insert_with(|| {
                python::resolve(&root)
                    .inspect(|path| println!("fast-checks Python: {}", path.display()))
            }) {
                Ok(path) => path.as_path(),
                Err(error) => {
                    let label = if prior.is_some() {
                        format!("previous/{}", step.label)
                    } else {
                        step.label
                    };
                    eprintln!("fast-checks: {label}: {error}");
                    checks.push(Check {
                        label: label.clone(),
                        rc: 1,
                        seconds: tick.elapsed().as_secs_f64(),
                    });
                    failures.push(label);
                    continue;
                }
            }
        } else {
            Path::new(&step.args[0])
        };
        let mut command = Command::new(program);
        if test {
            replay::scrub_test_env(&mut command);
        }
        if prior.is_some() && step.label == "affected-tests" {
            command.env("PYTHONPATH", root.join("src"));
        }
        if step.label == "affected-tests" {
            if let Some(binary) = &pytest_policy_cli {
                command
                    .env("PG_KEEPER_POLICY_BIN", binary)
                    .env("PLANGRAPH_BIN", binary);
            }
        }
        if step.label.starts_with("pg-worker/") && step.label.ends_with("/test") {
            command
                .env_remove("PG_JAIL_BIN")
                .env_remove("PG_RECORD_DIR")
                .env_remove("PG_TEMPORAL_CLI")
                .env("PG_FAST_CHECK_FIXTURES_ONLY", "1")
                .env("PG_JAIL", "off")
                .env("PG_TEST_ALLOW_UNJAILED", "1");
        }
        command
            .env_remove("PG_FAST_CHECK_PREVIOUS_RED")
            .env_remove(LEASED_SLOT_ENV)
            .args(&step.args[1..])
            .current_dir(&root)
            .env("FILESIZE_REQUIRE_BASE", &base)
            .env("NEWCODE_BASE", &base)
            .env("CHANGELOG_BASE", &base);
        if step.label.starts_with("pg-worker/") && step.label.ends_with("/test") {
            if !step.args.iter().skip(9).any(|arg| arg == "--") {
                command.arg("--");
            }
            command.arg("--show-output");
        }
        let range_start = red_tests.len();
        if prior.is_none() && retry_unchanged && step.label == "affected-tests" {
            command.env("PG_AFFECTED_SINGLE_ATTEMPT", "1");
        }
        let status = if let Some((pin, encoded, _mount, target, cargo_path, _deadline)) = &cargo {
            let jail = !(step.label.starts_with("pg-worker/") && step.label.ends_with("/test"));
            configure_cargo_check(&mut command, target, cargo_path.as_deref(), encoded, jail);
            pin.revalidate().map_err(|error| error.to_string())?;
            if matches!(step.label.as_str(), "affected-tests" | "rust-test-env") {
                red::pytest(&mut command, &mut red_tests)
            } else {
                run_step(&mut command, &step.args[0], target, &mut red_tests)
            }
        } else {
            for key in [
                "CARGO_TARGET_DIR",
                "CARGO_BUILD_BUILD_DIR",
                "CARGO_INCREMENTAL",
                "PG_JAIL_BIN",
                "PLANGRAPH_CARGO_TARGET_DIR",
                PIN_ENV,
            ] {
                command.env_remove(key);
            }
            if matches!(step.label.as_str(), "affected-tests" | "rust-test-env") {
                red::pytest(&mut command, &mut red_tests)
            } else {
                pg_worker_core::stall::spawn_retrying(&mut command)
                    .and_then(|mut child| child.wait())
            }
        }
        .map_err(|error| error.to_string())?;
        if status.success() && step.label == selector::PYTEST_POLICY_CLI {
            pytest_policy_cli = cargo.as_ref().map(|(_, _, _, target, _, _)| {
                target
                    .path
                    .join("debug")
                    .join(format!("plangraph{}", std::env::consts::EXE_SUFFIX))
            });
        }
        let mut success = status.success();
        if prior.is_none()
            && retry_unchanged
            && retry::is_test_failure(&step, status.code())
            && red_tests.len() > range_start
        {
            let lease = cargo.as_ref().map(|(_, _, _, target, _, _)| target);
            let still_red = red_tests
                .split_off(range_start)
                .into_iter()
                .filter(|failure| {
                    !retry::replay(
                        &root,
                        retry_paths.as_deref().unwrap_or(&paths),
                        &step,
                        &command,
                        failure,
                        lease,
                    )
                })
                .collect::<Vec<_>>();
            success = still_red.is_empty();
            red_tests.extend(still_red);
        }
        let seconds = tick.elapsed().as_secs_f64();
        #[rustfmt::skip]
        println!(
            "{} wall seconds: {:.3}",
            step.label,
            seconds
        );
        let label = if let Some(selector) = prior {
            if !success && red_tests.len() == range_start {
                red_tests.push(selector);
            }
            format!("previous/{}", step.label)
        } else {
            step.label
        };
        checks.push(stamp::Check {
            label: label.clone(),
            rc: if success {
                0
            } else {
                status.code().unwrap_or(-1)
            },
            seconds,
        });
        if !success {
            failures.push(label);
            if !lane && !test {
                break;
            }
        }
    }
    if base_replay_failed {
        failures.push("base-replay".into());
    }
    let result = finish(
        start.elapsed().saturating_sub(admission),
        &checks,
        &failures,
        results.as_deref(),
    );
    if !red_tests.is_empty() {
        println!("fast-checks red tests:");
        let mut printed = std::collections::HashSet::new();
        for test in red_tests.iter().filter(|test| printed.insert(*test)) {
            println!("{test}");
        }
    }
    if failures == ["affected-tests"]
        && !red_tests.is_empty()
        && red_tests
            .iter()
            .all(|row| row.starts_with("pytest-timeout "))
    {
        if let Some(busy) = crate::fast_check_dispatch::host_busy_timeout("affected-tests") {
            return Err(busy);
        }
    }
    result
}

/// Give the compiler and the test harness the same admitted target and build settings.
fn configure_cargo_check(
    command: &mut Command,
    target: &Held,
    path: Option<&std::ffi::OsStr>,
    encoded: &str,
    jail: bool,
) {
    if let Some(path) = path {
        command.env("PATH", path);
    }
    command
        .env_remove(LEASED_SLOT_ENV)
        .env("CARGO_TARGET_DIR", &target.path)
        .env("CARGO_BUILD_BUILD_DIR", &target.path)
        .env(PIN_ENV, encoded);
    pg_worker_core::rust_build::RustBuild::configure_suite(command);
    if jail {
        command.env("PG_JAIL_BIN", jail_binary(&target.path));
    }
}

fn finish(wall: Duration, checks: &[Check], failures: &[String], to: Option<&Path>) -> Result<()> {
    #[rustfmt::skip]
    println!(
        "fast-checks total wall seconds: {:.3}",
        wall.as_secs_f64()
    );
    let limit = WALL_BUDGET.as_secs();
    let budget = stamp::BudgetOverrun::new(wall.as_nanos(), limit).inspect(|_| {
        eprintln!("WARNING: fast-checks exceeded the {limit} second budget");
    });
    // The owned-worktree parent turns these lines into the head's receipt.
    if let Some(path) = to {
        let lines: String = checks.iter().map(|c| c.line() + "\n").collect();
        let lines = lines + &budget.map_or_else(String::new, |b| b.line() + "\n");
        std::fs::write(path, lines).map_err(|e| e.to_string())?;
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(format!("failed: {}", failures.join(", ")))
    }
}
