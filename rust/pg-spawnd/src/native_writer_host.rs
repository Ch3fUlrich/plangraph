//! Target-host execution for the placed native-Codex run kind.
use crate::native_writer::{self, DiskSample, Driver};
#[path = "native_writer_lab.rs"]
mod lab;
#[path = "native_writer_merge.rs"]
mod merge;
use pg_worker_core::cargo_build_target::{Placement, PIN_ENV};
use pg_worker_core::run::lifecycle;
use serde_json::{json, Value};
use std::path::Path;
use std::{
    fs,
    io::{Read, Seek, SeekFrom},
    path::PathBuf,
    process::Command,
};

/// Native Codex writer model (operator D-7223).
const WRITER_MODEL: &str = "gpt-6.2-sol";
const WRITER_EFFORT: &str = "high";
/// Use high effort unless the card carries an operator decision for a different effort.
pub(crate) fn writer_effort(card: &Value) -> Result<String, String> {
    let Some(effort) = card.get("effort").filter(|v| !v.is_null()) else {
        return Ok(WRITER_EFFORT.into());
    };
    let effort = effort
        .as_str()
        .filter(|e| ["medium", "high", "xhigh"].contains(e))
        .ok_or("effort_invalid: card.effort must be medium, high or xhigh")?;
    let decided = card["effort_decision"].as_str().is_some_and(|d| {
        d.strip_prefix("D-")
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    });
    if effort != WRITER_EFFORT && !decided {
        return Err(format!(
            "effort_needs_decision: card.effort {effort} requires card.effort_decision D-<n>"
        ));
    }
    Ok(effort.into())
}
/// A push target must be a branch ref.
fn check_push_ref(card: &Value) -> Result<(), String> {
    match card["push_ref"].as_str() {
        Some(target) if !target.starts_with("refs/heads/") => {
            Err("push_ref must name refs/heads/...".into())
        }
        _ => Ok(()),
    }
}
/// The launch options of a native writer card that no host state decides: the supervisor refuses
/// them after the run is registered, so a dispatch checks them before it admits or registers.
pub(crate) fn check_launch_card(card: &Value) -> Result<(), String> {
    check_push_ref(card)?;
    merge::request(card)?;
    writer_effort(card)?;
    review_route::review_override(card)?;
    Ok(())
}
/// Model and effort flags for the codex invocation; the ledger row records the same values.
fn model_args(effort: &str) -> [String; 6] {
    [
        "-m".into(),
        WRITER_MODEL.into(),
        "-c".into(),
        format!("model_reasoning_effort={effort}"),
        "-c".into(),
        "model_context_window=1000000".into(),
    ]
}

struct Host {
    cargo_slot: std::cell::OnceCell<pg_worker_core::cargo_pool::SlotLease>,
    #[cfg(test)]
    fixture_build: std::cell::OnceCell<tempfile::TempDir>,
    repo: PathBuf,
    lab: pg_worker_core::lab_profile::Lab,
    run_id: String,
    cwd: PathBuf,
    reviews: PathBuf,
    record_path: PathBuf,
    base_ref: String,
    merge_other: Option<String>,
    tool_path: String,
    /// Tests only: runs in place of `plangraph fast-checks --owned-worktree` (a build without
    /// `cfg(test)` has no way to replace the required command).
    #[cfg(test)]
    fast_checks_stand_in: Option<Vec<String>>,
    effort: String,
    /// Run state root holding `runs/<run-id>/`; review runs are recorded there too.
    state: PathBuf,
    /// Writer brief used to supply item keys, criteria and invariants to the reviewer.
    brief: String,
    /// `refs/heads/...` that receives the accepted head; None keeps the head on the host.
    push_ref: Option<String>,
    reviews_started: usize,
    review_override: Option<(String, String)>,
    /// Spawner CLI argv prefix that starts review runs (`review_cli`).
    review_cli: Vec<String>,
    /// Checkout of trusted plangraph sources for the family table; None uses the installed
    /// package. Never the writer's worktree: the change under review must not pick the
    /// families it is reviewed against.
    python_src: Option<PathBuf>,
}
fn output(command: &mut Command) -> Result<String, String> {
    let result = command.output().map_err(|e| e.to_string())?;
    if !result.status.success() {
        // A tool may report on stdout only; the failure carries both streams in full.
        return Err(format!(
            "command failed ({}):\nstdout: {}\nstderr: {}",
            result.status,
            String::from_utf8_lossy(&result.stdout).trim(),
            String::from_utf8_lossy(&result.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&result.stdout).trim().into())
}
impl Host {
    fn cargo_build(&self) -> Result<Placement, String> {
        if let Ok(record) = fs::read(&self.record_path) {
            let record: Value =
                serde_json::from_slice(&record).map_err(|error| error.to_string())?;
            if let Some(value) = record.get("cargo_build") {
                let pin: Placement =
                    serde_json::from_value(value.clone()).map_err(|error| error.to_string())?;
                pin.revalidate().map_err(|error| error.to_string())?;
                return Ok(pin);
            }
        }
        #[cfg(test)]
        {
            let directory = match self.fixture_build.get() {
                Some(directory) => directory,
                None => {
                    let directory = tempfile::tempdir().map_err(|error| error.to_string())?;
                    self.fixture_build.get_or_init(|| directory)
                }
            };
            Ok(Placement::legacy(directory.path().join("cargo-target")))
        }
        #[cfg(not(test))]
        Err("disk_low: native writer has no admitted cargo target".into())
    }

    /// Push `head` to `target` with its receipt in one push (a lane gets its designated receipt
    /// ref, any other branch is pushed alone). The caller holds the mutation guard.
    fn publish_head(&mut self, head: &str, target: &str) -> Result<(), String> {
        // Writer work is done. Host reclamation takes its own exclusive lease.
        self.end_cargo_target(false);
        // Resolve the target on the owning host, outside the Codex .git masks.
        if !cfg!(test)
            || commands::read_record(&self.record_path)
                .is_ok_and(|record| record.get("cargo_build").is_some())
        {
            let pin = self
                .cargo_build()
                .map_err(|error| format!("cargo push preflight: {error}"))?;
            pg_worker_core::disk_runtime::pre_push_cargo(&self.cwd, &pin)
                .map_err(|error| format!("cargo push preflight: {error}"))?;
        }
        pg_worker_core::fast_check_stamp::push_with_receipt(&self.cwd, head, target, |args| {
            let mut command = self.command("git");
            self.apply_cargo_target(&mut command)?;
            output(
                command
                    .arg("-C")
                    .arg(&self.cwd)
                    .args(args)
                    .env("PLANGRAPH_NATIVE_PUSH_RECORD", "1"),
            )
        })
    }
    fn command(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut command = Command::new(program);
        command.env("PATH", &self.tool_path);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;

            // Apply the run's mask in the child so concurrent daemon work keeps its own mask.
            // SAFETY: umask is async-signal-safe and the closure touches no shared Rust state.
            unsafe {
                command.pre_exec(|| {
                    libc::umask(0o022);
                    Ok(())
                });
            }
        }
        command
    }
    fn git(&self, args: &[&str]) -> Result<String, String> {
        output(self.command("git").arg("-C").arg(&self.cwd).args(args))
    }
    /// The Codex command line and environment of one writer turn: `workspace-write` with network
    /// access and the named writable roots, and only the allowlisted environment.
    fn writer_command(
        &self,
        codex: impl AsRef<std::ffi::OsStr>,
        session: Option<&str>,
        directory: &Path,
    ) -> Result<Command, String> {
        let pin = self.cargo_build()?;
        let cargo_target = self.prepare_turn_target(&pin)?;
        let git_dirs = crate::native_writer_sandbox::git_dirs(&self.cwd, Some(&self.tool_path))
            .map_err(|e| e.to_string())?;
        let roots = crate::native_writer_sandbox::writable_roots(
            cargo_target,
            &self.reviews,
            directory,
            &git_dirs,
        );
        let mut command = self.command(codex);
        crate::native_writer_sandbox::apply_env(&mut command, std::env::vars_os(), &self.tool_path);
        command.env(
            "PG_WRITER_PLAN_ITEMS",
            serde_json::to_string(&context::item_keys(&self.brief)).map_err(|e| e.to_string())?,
        );
        session::language_env(self, &mut command, directory);
        if let Some(words) = review::scrub_words() {
            command.env("PLANGRAPH_SCRUB_WORDS", words);
        }

        // Exec-level flags apply to fresh and resumed turns, including saved sessions
        // whose sandbox permissions were built from an earlier invocation.
        command
            .arg("exec")
            .arg("--cd")
            .arg(&self.cwd)
            .arg("--add-dir")
            .arg(&git_dirs[1]);
        if let Some(id) = session {
            command.args(["resume", id]);
        }
        let settings = pg_worker_core::rust_build::RustBuild::current();
        let running = pg_worker_core::cargo_pool::busy_slots(&pin.primary).unwrap_or(1);
        let jobs = settings.jobs(pg_worker_core::cargo_pool::host_cores(), running);
        command.current_dir(&self.cwd);
        settings.apply(&mut command, jobs);
        command
            .env("PLANGRAPH_CARGO_TARGET_DIR", &pin.primary)
            .env("CARGO_TARGET_DIR", cargo_target)
            .env("CARGO_BUILD_BUILD_DIR", cargo_target)
            .args(["--json"])
            .args(model_args(&self.effort))
            .args(["-c", "approval_policy=never"])
            .args(crate::native_writer_sandbox::sandbox_args(&roots).map_err(|e| e.to_string())?)
            .arg("-o")
            .arg(directory.join(if self.lab.enabled {
                "lab-tmp/native.last"
            } else {
                "native.last"
            }))
            .arg("-");
        if self.lab.enabled {
            return self.lab_writer_command(command, roots, directory, cargo_target);
        }
        Ok(command)
    }
    fn ledger_row(&self, record: &Value) -> Result<Value, String> {
        let directory = self
            .record_path
            .parent()
            .ok_or("record directory missing")?;
        let mut log = String::new();
        match fs::File::open(directory.join("native.log")) {
            Ok(mut file) => {
                let offset = record["resume_from"]["log_offset"].as_u64().unwrap_or(0);
                file.seek(SeekFrom::Start(offset))
                    .map_err(|e| e.to_string())?;
                file.read_to_string(&mut log).map_err(|e| e.to_string())?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.to_string()),
        }
        let item = record["item_key"].as_str();
        let mut lines = Value::Null;
        let mut done = item.map(|_| 0);
        if let (Some(base), Some(head)) = (
            record["resume_from"]["head"]
                .as_str()
                .or_else(|| record["base_sha"].as_str()),
            record["final_head"].as_str(),
        ) {
            let numstat = |from| self.git(&["diff", "--numstat", from, head, "--"]);
            let stat = match self.clean_ledger_main(record, base, head) {
                Some(main) => numstat(main).or_else(|_| numstat(base)),
                None => numstat(base),
            }?;
            let mut total = 0u64;
            for line in stat.lines() {
                for count in line.split('\t').take(2) {
                    if count != "-" {
                        total = total
                            .checked_add(count.parse::<u64>().map_err(|e| e.to_string())?)
                            .ok_or("changed lines overflow")?;
                    }
                }
            }
            lines = json!(total);
            if record["exit_code"] == 0 {
                let trailers = self.git(&[
                    "log",
                    "--format=%(trailers:key=Plan-Item,valueonly)",
                    &format!("{base}..{head}"),
                    "--",
                ])?;
                done = item.map(|key| u64::from(trailers.lines().any(|line| line.trim() == key)));
            }
        }
        let wall = record["ended"]
            .as_f64()
            .zip(record["started"].as_f64())
            .filter(|(end, start)| end >= start)
            .map(|(end, start)| (end - start) / 60.0);
        let accepted = record["review"]["verdict"] == "ACCEPT";
        let mut row = json!({"schema_version":1,"kind":"writer","run_id":record["run_id"],
            "host":record["host"],"model":WRITER_MODEL,"effort":self.effort,
            "started":record["started"],"ended":record["ended"],"exit_code":record["exit_code"],
            "item_key":record["item_key"],"items_given":item.map(|_| 1),"items_done":done,
            "changed_lines":lines,"wall_minutes":wall,"tokens":crate::writer_ledger::tokens(&log)?,
            "review_rounds":record["review_rounds"],
            "high_held":accepted.then_some(0),"med_held":accepted.then_some(0)});
        if let Some(number) = record["resume_number"].as_u64() {
            row["resume_number"] = json!(number);
        }
        Ok(row)
    }
    /// List the paths in the committed head delta, including both sides of renames.
    fn committed_paths(&self, base: &str, head: &str) -> Result<Vec<String>, String> {
        let diff = Self::listing_in(self.command("git").current_dir(&self.cwd).args([
            "diff",
            "--name-only",
            "--no-renames",
            "-z",
            &format!("{base}...{head}"),
            "--",
        ]))?;
        Ok(diff
            .split('\0')
            .filter(|path| !path.is_empty())
            .map(str::to_owned)
            .collect())
    }

    /// Scan the actual head diff for cross-language test references.
    fn tests_for_head(&self, base: &str, head: &str) -> Result<Vec<String>, String> {
        let paths = self.committed_paths(base, head)?;
        let paths: Vec<_> = paths.iter().map(String::as_str).collect();
        pg_spawnd::batch_writer_brief::named_tests(&self.repo, &self.cwd, &paths)
    }

    /// Refuse omitted tests on branches whose writer brief declares its inventory.
    fn check_writer_test_inventory(&self, head: &str) -> Result<(), String> {
        if pg_spawnd::batch_writer_brief::has_test_inventory(&self.brief) {
            let required = self.tests_for_head(&self.base_pin(), head)?;
            pg_spawnd::batch_writer_brief::include_required_tests(
                &mut self.brief.clone(),
                &required,
            )?;
        }
        Ok(())
    }

    fn base_pin(&self) -> String {
        format!("refs/plangraph/native/{}/base", self.run_id)
    }
    /// Sample the worktree or its nearest existing ancestor before checkout creation.
    fn worktree_free(&self) -> Result<DiskSample, String> {
        for path in self
            .cwd
            .ancestors()
            .filter(|path| !path.as_os_str().is_empty())
        {
            match pg_worker_core::disk_runtime::disk_usage(path) {
                Ok(bytes) => {
                    return Ok(DiskSample {
                        path: path.into(),
                        bytes,
                    })
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(format!("disk probe at {}: {error}", path.display())),
            }
        }
        Err(format!(
            "worktree filesystem unavailable at {}",
            self.cwd.display()
        ))
    }
    /// Sample both admitted filesystems and retain the path of the smaller reading.
    fn free(&self) -> Result<DiskSample, String> {
        let pin = self.cargo_build()?;
        let checkout = self.worktree_free()?;
        if let Some(path) = pin.mount {
            let bytes = pg_worker_core::disk_runtime::disk_usage(&path)
                .map_err(|error| format!("disk probe at {}: {error}", path.display()))?;
            if bytes < checkout.bytes {
                return Ok(DiskSample { path, bytes });
            }
        }
        Ok(checkout)
    }
    /// Run the local check path used by the writer and local fixtures.
    fn fast_checks_with_scrub(
        &mut self,
        head: &str,
        scrub: Option<&Path>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.fast_checks_with_scrub_at(head, scrub, &Value::Null)
    }

    /// Run the owned gates and the selected host's checks for an exact head.
    #[rustfmt::skip]
    fn fast_checks_with_scrub_at(&mut self, head: &str, scrub: Option<&Path>, placement: &Value) -> Result<(), Box<dyn std::error::Error>> {
        let _guard = crate::writer_control::mutation_guard(&self.record_path)?;
        if self.git(&["rev-parse", "HEAD"])? != head {
            return Err(format!("worktree is not at {head}").into());
        }
        let stamp = self.stamp(head)?;
        match fs::remove_file(&stamp) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        fs::create_dir_all(stamp.parent().ok_or("stamp directory missing")?)?;
        self.session_excerpt(&stamp)?;
        let (mut log, _) = self.checks_run(scrub)?;
        let remote = placement["remote"].as_str();
        let record = if self.record_path.is_file() {
            commands::read_record(&self.record_path)?
        } else {
            Value::Null
        };
        let previous = record["previous_fast_check_failures"].as_array()
            .filter(|tests| !tests.is_empty())
            .map(serde_json::to_string)
            .transpose()?;
        let shared = match remote {
            Some(host) => self.remote_fast_checks(host, head, previous.as_deref())?,
            None => {
                let mut command = self.fast_checks_command()?;
                if let Some(previous) = previous {
                    command.env("PG_FAST_CHECK_PREVIOUS_RED", previous);
                } else {
                    command.env_remove("PG_FAST_CHECK_PREVIOUS_RED");
                }
                command.current_dir(&self.cwd).output()?
            }
        };
        let [stdout, stderr] = [&shared.stdout, &shared.stderr].map(|bytes| String::from_utf8_lossy(bytes));
        let block = format!("== plangraph fast-checks --owned-worktree ({})\nstdout:\n{stdout}{}stderr:\n{stderr}",
            shared.status, if stdout.ends_with('\n') { "" } else { "\n" });
        log.push_str(&block);
        pg_worker_core::run::record_io::atomic_write_private(&stamp.with_extension("log"), log.as_bytes())?;
        if let Some(error) = check_host::shared_check_error(&shared.status, remote.map(|_| stdout.as_ref()), &block) {
            return Err(error.into());
        }
        let receipt = pg_worker_core::worktree::fast_check_stamp(&self.cwd, head)?;
        let text = match remote {
            Some(_) => {
                let text = transported_receipt(&stdout, head)?;
                pg_worker_core::fast_check_stamp::import_green(&self.cwd, head, &text)?;
                text
            }
            None => fs::read_to_string(receipt).map_err(|e| format!("no shared receipt: {e}"))?,
        };
        if !pg_worker_core::fast_check_stamp::text_is_green(&text, head) {
            return Err(format!("shared receipt of {head} is not green").into());
        }
        let skips = review::native_skips(&stdout, &stderr);
        fs::write(stamp, format!("{}\n{skips}", text.trim_end_matches('\n'))).map_err(Into::into)
    }
}
#[rustfmt::skip]
fn receipt_text(text: &str) -> &str {
    let Some((receipt, block)) = text.rsplit_once("\nskips ") else { return text };
    let mut rows = block.lines();
    let count = rows.next().and_then(|n| n.parse::<usize>().ok());
    let actual = rows.try_fold(0, |n, row| row.strip_prefix("skip ")?.split_once(" reason=").map(|_| n + 1));
    if actual.is_some() && actual == count { receipt } else { text }
}
impl Host {
    fn prepare_at(&self, expected: Option<&str>) -> Result<String, String> {
        if !self.base_ref.starts_with("refs/heads/") && !self.base_ref.starts_with("refs/tags/") {
            return Err("base_ref must name a refs/heads/ or refs/tags/ ref".into());
        }
        output(
            self.command("git")
                .arg("-C")
                .arg(&self.repo)
                .args(["check-ref-format", &self.base_ref]),
        )?;
        // Pin the base in a per-run namespace: parallel fetches cannot change this base.
        let pin = self.base_pin();
        self.pin_base(&pin)?;
        let base = output(
            self.command("git")
                .arg("-C")
                .arg(&self.repo)
                .args(["rev-parse", &format!("{pin}^{{commit}}")]),
        )?;
        if expected.is_some_and(|expected| expected != base) {
            return Err("native worktree base differs from the admitted batch base".into());
        }
        fs::create_dir_all(self.cwd.parent().ok_or("worktree parent missing")?)
            .map_err(|e| e.to_string())?;
        if let Some(other) = &self.merge_other {
            self.prepare_merge_clone(&base, other)?;
        } else {
            self.admit_review_main(&base)?;
            let _creation =
                pg_worker_core::worktree::mutation_lock(&self.repo).map_err(|e| e.to_string())?;
            output(
                self.command("git")
                    .arg("-C")
                    .arg(&self.repo)
                    .args(["worktree", "add", "--detach"])
                    .arg(&self.cwd)
                    .arg(&base),
            )?;
        }
        fs::create_dir_all(&self.reviews).map_err(|e| e.to_string())?;
        Ok(base)
    }
}

/// Thread-local stand-ins for one test that drives the real `Actions` against a fake writer
/// turn and review seat. Nothing is installed by default, so other tests use the real path.
#[cfg(test)]
pub(super) mod test_seam {
    use std::cell::RefCell;

    thread_local! {
        static TURN: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
        static REVIEW: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
    }

    pub(super) fn install(turn: Option<Vec<String>>, review: Option<Vec<String>>) {
        TURN.with(|slot| *slot.borrow_mut() = turn);
        REVIEW.with(|slot| *slot.borrow_mut() = review);
    }

    pub(super) fn turn() -> Option<Vec<String>> {
        TURN.with(|slot| slot.borrow().clone())
    }

    pub(super) fn review() -> Option<Vec<String>> {
        REVIEW.with(|slot| slot.borrow().clone())
    }
}

#[cfg(test)]
fn run_turn_stand_in(
    host: &Host,
    argv: &[String],
    session: Option<&str>,
) -> Result<String, String> {
    let mut command = host.command(&argv[0]);
    command
        .args(&argv[1..])
        .current_dir(&host.cwd)
        .env("PLANGRAPH_STAND_IN_SESSION", session.unwrap_or(""));
    let output = command.output().map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(format!("turn stand-in failed ({})", output.status));
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .rev()
        .find_map(|line| line.trim().strip_prefix("SESSION: ").map(str::to_owned))
        .ok_or_else(|| "turn stand-in printed no SESSION line".into())
}

#[cfg(test)]
fn run_review_stand_in(host: &Host, argv: &[String], head: &str) -> Result<Value, String> {
    let mut command = host.command(&argv[0]);
    command
        .args(&argv[1..])
        .current_dir(&host.cwd)
        .env("PLANGRAPH_STAND_IN_REVIEW_HEAD", head);
    let output = command.output().map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(format!("review stand-in failed ({})", output.status));
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .rev()
        .find_map(|line| serde_json::from_str::<Value>(line.trim()).ok())
        .ok_or_else(|| "review stand-in printed no JSON".into())
}

impl Driver for Host {
    /// Report the limiting filesystem and its available bytes.
    fn disk_free(&mut self) -> Result<DiskSample, String> {
        self.free()
    }
    fn prepare(&mut self) -> Result<String, String> {
        self.prepare_at(None)
    }
    fn refresh_base(&mut self) -> Result<String, String> {
        let _guard = crate::writer_control::mutation_guard(&self.record_path)?;
        self.git(&[
            "fetch",
            "origin",
            "+refs/heads/main:refs/remotes/origin/main",
        ])?;
        // Preserve writer commits and dirty files: conflicts fail closed for the orchestrator.
        self.git(&["merge", "--no-edit", "origin/main"])?;
        self.git(&["rev-parse", "origin/main"])
    }
    fn prepare_review(&mut self, head: &str) -> Result<Option<native_writer::ReviewBase>, String> {
        self.prepare_review_base(head).map(Some)
    }
    fn prepare_context(&mut self, commit: &str) -> Result<Option<Value>, String> {
        let command = || {
            let mut command = self.command("pg-ctx");
            command
                .current_dir(&self.cwd)
                .args(["nav-build", "--commit", commit]);
            command
        };
        native_writer::nav::build_default_index(command, commit)
    }
    /// Prepare navigation and record slot admission independently of Codex turn time.
    fn end_cargo_target(&mut self, completed: bool) {
        Host::end_cargo_target(self, completed);
    }
    fn prepare_turn(&mut self, record: &mut Value) -> Result<(), String> {
        #[cfg(test)]
        if test_seam::turn().is_some() {
            return Ok(());
        }
        if record["nav_index"].is_null() {
            native_writer::nav::admit(self, record, 5).map_err(|(_, error)| error)?;
        }
        if self.cargo_slot.get().is_some() {
            return Ok(());
        }
        let pin = self.cargo_build()?;
        record["cargo_slot_wait"] = json!({"started": chrono::Utc::now().to_rfc3339()});
        self.save(record)?;
        let outcome = self.cargo_slot(&pin).map(|_| ());
        record["cargo_slot_wait"]["ended"] = json!(chrono::Utc::now().to_rfc3339());
        self.save(record)?;
        outcome
    }
    fn execute(&mut self, session_id: Option<&str>, prompt: &str) -> Result<String, String> {
        #[cfg(test)]
        {
            if let Some(argv) = test_seam::turn() {
                return run_turn_stand_in(self, &argv, session_id);
            }
        }
        session::execute(self, session_id, prompt)
    }
    fn language_refusal(&self) -> Result<Option<String>, String> {
        session::language_refusal(self)
    }
    fn skill(&mut self, name: &str) -> Result<String, String> {
        let shown = self
            .command("git")
            .arg("-C")
            .arg(&self.cwd)
            .args(["show", &format!("origin/main:skills/{name}/SKILL.md")])
            .output()
            .map_err(|e| e.to_string())?;
        if shown.status.success() {
            return String::from_utf8(shown.stdout).map_err(|e| e.to_string());
        }
        // No origin/main in the checkout: the working-tree copy is the same file.
        std::fs::read_to_string(
            std::path::Path::new(&self.cwd).join(format!("skills/{name}/SKILL.md")),
        )
        .map_err(|e| format!("skill unreadable: {e}"))
    }
    fn head(&mut self) -> Result<String, String> {
        self.git(&["rev-parse", "HEAD"])
    }
    /// Ignore writer artifacts and check tracked worktree and index changes.
    fn tracked_changes(&mut self) -> Result<bool, String> {
        self.git(&["status", "--porcelain", "--untracked-files=no"])
            .map(|status| !status.is_empty())
    }
    /// Pin the commit even if the intake command is unavailable.
    fn collect_alpha(&mut self, head: &str) -> Result<Option<Value>, String> {
        let reference = format!("refs/plangraph/alpha-outbox/{head}");
        if self.merge_other.is_some() {
            self.mirror_merge_head(head, &reference)?;
        } else {
            self.git(&["update-ref", &reference, head])?;
        }
        let row = output(
            self.command("plangraph")
                .args(["land-train", "alpha", "--repo"])
                .arg(&self.repo)
                .args(["--head", head, "--publish", "yes"]),
        )?;
        serde_json::from_str(&row)
            .map(Some)
            .map_err(|error| error.to_string())
    }
    fn has_commits_beyond(&mut self, base: &str, head: &str) -> Result<bool, String> {
        self.git(&[
            "rev-list",
            "--max-count=1",
            "--end-of-options",
            &format!("{base}..{head}"),
            "--",
        ])
        .map(|commits| !commits.is_empty())
    }
    fn fast_checks(&mut self, head: &str) -> Result<(), String> {
        self.check_writer_test_inventory(head)?;
        // The turns up to this head are bound to it before the gates run, so a head whose gate
        // fails keeps its own output and the next head starts after it.
        // The shared exact-head fast checks (affected tests, lints, formatting): the same command
        // a human writer runs, and the only producer of the receipt a lane push needs.
        // The exact-head gate output, named in the review brief next to the stamp.
        self.fast_checks_with_scrub(head, review::scrub_words().as_deref())
            .map_err(|e| e.to_string())
    }
    /// Read the check child's queue record from the native run's state directory.
    fn cargo_check_waits(&self) -> Option<Value> {
        let now = pg_worker_core::run::finalize::now() as u64;
        let waits = pg_worker_core::cargo_pool::check_queue_waits(&self.state, now).ok()?;
        let waits = waits
            .into_iter()
            .filter(|wait| wait.run_id == self.run_id)
            .collect::<Vec<_>>();
        (!waits.is_empty()).then(|| json!(waits))
    }
    fn place_fast_checks(&mut self, record: &Value) -> Option<Value> {
        #[cfg(test)]
        if self.fast_checks_stand_in.is_some() {
            return None;
        }
        Some(self.check_placement(record))
    }

    fn fast_checks_at(&mut self, head: &str, placement: &Value) -> Result<(), String> {
        if placement["remote"].is_null() {
            return self.fast_checks(head);
        }
        self.check_writer_test_inventory(head)?;
        self.fast_checks_with_scrub_at(head, review::scrub_words().as_deref(), placement)
            .map_err(|error| error.to_string())
    }
    fn stamped(&mut self, head: &str) -> bool {
        let Ok(_guard) = crate::writer_control::mutation_guard(&self.record_path) else {
            return false;
        };
        self.stamp(head).is_ok_and(|stamp| {
            fs::read_to_string(stamp).is_ok_and(|text| {
                pg_worker_core::fast_check_stamp::text_is_green(receipt_text(&text), head)
            })
        })
    }
    fn review(&mut self, head: &str, previous: Option<&Value>) -> Result<Value, String> {
        #[cfg(test)]
        {
            if let Some(argv) = test_seam::review() {
                return run_review_stand_in(self, &argv, head);
            }
        }
        self.review_run(head, previous)
    }
    fn small_check_fix(&self, accepted: &str, fixed: &str) -> bool {
        self.check_fix_within_review(accepted, fixed)
            .unwrap_or(false)
    }

    fn pre_review_gates(&mut self) -> Result<(), String> {
        self.gates_with_scrub(review::scrub_words().as_deref())?;
        self.pre_review_lints()
    }

    fn gates(&mut self) -> Result<(), String> {
        self.gates_with_scrub(review::scrub_words().as_deref())?;
        if self.lab.enabled {
            self.run_lab_gate()?;
            self.git(&["diff", "--exit-code", "HEAD", "--"])?;
        }
        Ok(())
    }
    fn push(&mut self, head: &str) -> Result<Option<String>, String> {
        let Some(target) = self.push_ref.clone() else {
            return Ok(None);
        };
        let _guard = crate::writer_control::mutation_guard(&self.record_path)?;
        self.publish_head(head, &target)?;
        if self.lab.enabled {
            let branch = target
                .strip_prefix("refs/heads/")
                .ok_or("invalid lab lane ref")?;
            let base = self
                .base_ref
                .strip_prefix("refs/heads/")
                .ok_or("invalid lab base ref")?;
            pg_spawnd::step_runner_shell::draft_pr(
                branch,
                Some(base),
                &format!("Lab writer {}", self.run_id),
                "Held-out checks passed. Human review and merge required.",
                |args| {
                    output(
                        self.command(&args[0])
                            .current_dir(&self.cwd)
                            .args(&args[1..]),
                    )
                },
            )?;
        }
        Ok(Some(target))
    }
    fn record_quota(&mut self, limit: &crate::native_writer::quota::Limit) -> Result<(), String> {
        let mut argv = vec![
            "quota-result".into(),
            "--model".into(),
            WRITER_MODEL.into(),
            "--harness".into(),
            "codex".into(),
            "--error".into(),
            "Error: usage limit reached.".into(),
        ];
        if let Some(reset) = limit.reset_epoch {
            argv.extend(["--reset-at".into(), reset.to_string()]);
        }
        match crate::adapter::Adapter(&self.state).run(&argv, std::time::Duration::from_secs(10)) {
            Ok((0, _, _)) => Ok(()),
            Ok((code, _, stderr)) => Err(format!("quota-result exit {code}: {stderr}")),
            Err(_) => Err("quota-result adapter did not run".into()),
        }
    }
    fn pending_steer(&self, record: &Value) -> Result<Vec<crate::native_steer::Message>, String> {
        let directory = self
            .record_path
            .parent()
            .ok_or("record directory missing")?;
        crate::native_steer::pending(directory, record)
    }
    fn define_writer_slices(&self, record: &Value, head: &str) -> Result<Option<Value>, String> {
        self.register_writer_slices(record, head)
    }
    fn save(&mut self, record: &Value) -> Result<(), String> {
        let mut record = record.clone();
        if let Some(directory) = self.record_path.parent() {
            crate::native_steer::project_admissions(directory, &mut record)?;
        }
        record["cwd"] = json!(self.cwd);
        record["review_dir"] = json!(self.reviews);
        self.bind_writer_artifact_paths(&mut record);
        if let Some(lease) = self.cargo_slot.get() {
            record["cargo_slot"] = json!({"index": lease.slot_index, "target": lease.path});
        }
        if record["plan"]["effort"].is_object() {
            record["attempt_capture"] = json!(1);
        }
        lifecycle::publish(&self.state, &self.record_path, &record).map_err(|e| e.to_string())?;
        let ledger = if record["ended"].is_number() {
            self.ledger_row(&record).and_then(|row| {
                crate::writer_ledger::append(
                    self.record_path
                        .parent()
                        .ok_or("record directory missing")?,
                    &row,
                )
            })
        } else {
            Ok(())
        };
        if let Err(error) = &ledger {
            record["ledger_error"] = json!(error);
            lifecycle::publish(&self.state, &self.record_path, &record)
                .map_err(|e| e.to_string())?;
        }
        ledger
    }
}
#[path = "native_writer_commands.rs"]
mod commands;
pub(crate) use commands::{execute, resume, resume_saved};
#[cfg(target_os = "linux")]
#[path = "native_batch_steps.rs"]
mod batch_steps;
#[cfg(target_os = "linux")]
pub(crate) use batch_steps::execute as execute_batch_steps;
#[path = "native_writer_base.rs"]
mod base;
#[cfg(target_os = "linux")]
#[path = "native_batch_services.rs"]
mod batch_services;
#[cfg(target_os = "linux")]
#[path = "native_batch_steps_actions.rs"]
mod batch_steps_actions;
#[path = "native_writer_cargo.rs"]
mod cargo;
#[path = "native_writer_context.rs"]
mod context;
#[cfg(test)]
#[path = "native_writer_drops.rs"]
mod drops;
#[path = "native_writer_review.rs"]
mod review;
#[path = "native_writer_review_group.rs"]
pub(crate) mod review_group;
#[path = "native_writer_review_part_join.rs"]
mod review_part_join;
#[path = "native_writer_review_route.rs"]
mod review_route;
#[path = "native_writer_session.rs"]
mod session;
#[cfg(test)]
use review::review_diff_base;
pub(crate) use review::review_record_verdict;
#[cfg(test)]
use review::{review_run_text, review_verdict};
#[cfg(test)]
#[path = "native_writer_base_tests.rs"]
mod base_tests;
// The test-support dev dependency enables the fixture mount on debug Linux.
#[cfg(all(test, target_os = "linux", debug_assertions))]
#[path = "native_writer_host_request_fixture.rs"]
mod request_fixture;
#[cfg(test)]
#[path = "native_writer_review_range_tests.rs"]
mod review_range_tests;
#[cfg(test)]
#[path = "native_writer_host_review_tests.rs"]
mod review_tests;
#[cfg(test)]
#[path = "native_writer_host_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "native_writer_host_sandbox_tests.rs"]
mod sandbox_tests;

#[path = "native_writer_slices.rs"]
mod slices;

#[path = "native_writer_check_host.rs"]
mod check_host;
use check_host::transported_receipt;
