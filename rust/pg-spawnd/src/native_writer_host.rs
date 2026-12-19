//! Target-host execution for the placed native-Codex run kind.
use crate::native_writer::{self, DiskSample, Driver};
#[path = "native_writer_host_disk.rs"]
mod disk;
#[path = "native_writer_effort.rs"]
mod effort;
#[path = "native_writer_interpreter.rs"]
mod interpreter;
#[path = "native_writer_lab.rs"]
mod lab;
#[path = "native_writer_host_ledger.rs"]
mod ledger;
#[path = "native_writer_outputs.rs"]
pub(crate) mod outputs;
#[path = "native_writer_recovery.rs"]
pub(crate) mod recovery;
pub(crate) use effort::writer_effort;
#[path = "native_writer_merge.rs"]
mod merge;
use pg_worker_core::cargo_build_target::{Placement, PIN_ENV};
use pg_worker_core::fast_check_stamp::push_with_receipt::Pending as PendingPublication;
use pg_worker_core::run::lifecycle;
use serde_json::{json, Value};
use std::path::Path;
use std::{
    fs,
    path::PathBuf,
    process::{Command, ExitStatus},
};

/// Lead native Codex writer model and its default effort.
const WRITER_MODEL: &str = "gpt-6.2-sol";
const WRITER_EFFORT: &str = "high";
#[derive(Clone, Copy, PartialEq, Eq)]
enum PublicationPurpose {
    Accepted,
    QuotaStop,
}

enum WriterInvocation<'a> {
    Turn(Option<&'a str>),
    WriteProbe(&'a Path),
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
pub(crate) fn check_launch_card(card: &Value) -> Result<String, String> {
    check_push_ref(card)?;
    merge::request(card)?;
    let effort = writer_effort(card)?;
    review_route::review_override(card)?;
    Ok(effort)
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
    cargo_slot: std::cell::OnceCell<cargo::WriterTarget>,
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
    #[cfg(not(test))]
    admitted_review_python: Option<pg_worker_core::writer_families::ReviewPython>,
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
fn shared_check_error(status: &ExitStatus, output: &str) -> Option<String> {
    if let Some(error) = check_busy_error(status.code(), output) {
        Some(error)
    } else if status.success() {
        None
    } else {
        Some(format!(
            "plangraph fast-checks failed ({status}):\n{output}"
        ))
    }
}

/// Both busy exits allow retrying the same head. Keep their reasons for host placement.
fn check_busy_error(code: Option<i32>, output: &str) -> Option<String> {
    use pg_worker_core::fast_check_stamp::{BUSY_EXIT, HOST_BUSY_EXIT};
    let reason = match code? {
        BUSY_EXIT => native_writer::FAST_CHECKS_BUSY,
        HOST_BUSY_EXIT => native_writer::HOST_BUSY,
        _ => return None,
    };
    Some(format!("{reason}: {output}"))
}

impl Host {
    /// Select the same public project scope as non-native writer launches.
    fn memory_scope(&self) -> Option<String> {
        let card = commands::read_record(&self.record_path)
            .ok()
            .and_then(|record| {
                crate::native_writer_scope::read_verified_request(
                    &record,
                    &self.record_path.with_file_name("native-request.json"),
                )
                .ok()
            })
            .and_then(|request| request.get("card").cloned())
            .unwrap_or_else(|| json!({"repo":self.repo}));
        crate::memory_legs::public_scope(&crate::memory_legs::card_project(&card))
    }

    /// Name the run-local envelope file outside the writer's Git checkout.
    fn memory_handoff(&self) -> Option<PathBuf> {
        let run = self.record_path.parent()?.canonicalize().ok()?;
        let cwd = self.cwd.canonicalize().ok()?;
        let directory = if self.lab.enabled {
            run.join("lab-tmp")
        } else {
            run
        };
        (!directory.starts_with(cwd)).then(|| directory.join("native-memory.jsonl"))
    }

    /// Read the private interpreter binding from the writer's saved admission.
    fn review_python(
        &self,
        record: &Value,
    ) -> Result<Option<pg_worker_core::writer_families::ReviewPython>, String> {
        match record.get("review_python") {
            Some(_) => {
                interpreter::configured_review_python(record, &self.repo, &self.state, &self.run_id)
                    .map(Some)
                    .map_err(|reason| format!("review_interpreter_unavailable: {reason}"))
            }
            None if cfg!(test) => Ok(None),
            None => Err("review_interpreter_unavailable: no saved interpreter pin".into()),
        }
    }

    /// Select the admitted helper interpreter, supplying an unpinned command in unit fixtures.
    fn helper_python(
        &self,
        pin: Option<&pg_worker_core::writer_families::ReviewPython>,
    ) -> Command {
        let mut command = pin.map_or_else(
            || pg_worker_core::writer_families::python_command(self.python_src.as_deref()),
            pg_worker_core::writer_families::ReviewPython::command,
        );
        command.env("PATH", &self.tool_path);
        command
    }

    /// Query the test inventory from the owning checkout with the admitted import environment.
    fn named_tests(
        &self,
        pin: Option<&pg_worker_core::writer_families::ReviewPython>,
        checkout: &Path,
        paths: &[&str],
    ) -> Result<Vec<String>, String> {
        let mut command = self.helper_python(pin);
        command.current_dir(&self.repo);
        pg_spawnd::batch_writer_brief::named_tests(command, &self.repo, checkout, paths)
    }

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

    /// Run publication Git with the pinned Cargo environment only when the hook needs it.
    fn publication_git(&self, args: &[&str]) -> Result<String, String> {
        let mut command = self.command("git");
        command
            .arg("-C")
            .arg(&self.cwd)
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0");
        if matches!(args, ["push", ..] | ["--no-replace-objects", "push", ..]) {
            self.apply_cargo_target(&mut command)?;
            command.env_remove("PLANGRAPH_WRITER_LAUNCH_BASE");
            if self.record_path.is_file() {
                let record = commands::read_record(&self.record_path)?;
                if let Some(base) = record["admitted_base_sha"]
                    .as_str()
                    .or(record["base_sha"].as_str())
                {
                    command.env("PLANGRAPH_WRITER_LAUNCH_BASE", base);
                }
            }
            let state = self
                .record_path
                .parent()
                .ok_or("record directory missing")?;
            let trace =
                tempfile::NamedTempFile::new_in(state).map_err(|error| error.to_string())?;
            command
                .env("PLANGRAPH_NATIVE_PUSH_RECORD", "1")
                .env("GIT_TRACE2_EVENT", trace.path());
            return output(&mut command).map_err(|failure| {
                let trace = fs::read_to_string(trace.path()).unwrap_or_default();
                preflight::trace_push_failure(&trace, failure)
            });
        }
        output(&mut command)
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
    /// Build a confined Codex launch with the current checkout and its writable caches.
    fn writer_command(
        &self,
        codex: impl AsRef<std::ffi::OsStr>,
        session: Option<&str>,
        directory: &Path,
    ) -> Result<Command, String> {
        self.writer_command_for_platform(codex, session, directory, cfg!(windows))
    }

    /// Build the same turn command for an explicit platform in fixtures.
    fn writer_command_for_platform(
        &self,
        codex: impl AsRef<std::ffi::OsStr>,
        session: Option<&str>,
        directory: &Path,
        windows: bool,
    ) -> Result<Command, String> {
        self.sandboxed_writer_command(codex, directory, windows, WriterInvocation::Turn(session))
    }

    /// Build the probe with the writer's lease, workspace-write roots and lab scope.
    fn write_probe_command(&self, codex: &Path) -> Result<Command, String> {
        let directory = self
            .record_path
            .parent()
            .ok_or("record directory missing")?;
        let executable = std::env::current_exe().map_err(|error| error.to_string())?;
        self.sandboxed_writer_command(
            codex,
            directory,
            cfg!(windows),
            WriterInvocation::WriteProbe(&executable),
        )
    }

    /// Prepare the shared environment and mounting policy for an exec turn or a write probe.
    fn sandboxed_writer_command(
        &self,
        codex: impl AsRef<std::ffi::OsStr>,
        directory: &Path,
        windows: bool,
        invocation: WriterInvocation<'_>,
    ) -> Result<Command, String> {
        use crate::native_writer_sandbox::create_directory;
        self.validate_outputs(&json!({}))?;
        let run_root = directory.parent().ok_or("run directory parent missing")?;
        create_directory(run_root, directory)
            .map_err(|error| format!("writer temp directory: {error}"))?;
        self.prepare_reviews_directory()?;
        let pin = self.cargo_build()?;
        let cargo_target = self.prepare_turn_target(&pin)?;
        let git_dirs = crate::native_writer_sandbox::git_dirs(&self.cwd, Some(&self.tool_path))
            .map_err(|e| e.to_string())?;
        let mut roots = crate::native_writer_sandbox::writable_roots(
            cargo_target,
            &self.reviews,
            directory,
            &git_dirs,
        );
        let mut command = self.command(codex);
        crate::native_writer_sandbox::apply_env(&mut command, std::env::vars_os(), &self.tool_path);
        command.env(
            pg_worker_core::run::record::HELPER_OWNER_ENV,
            &self.record_path,
        );
        let temporary = directory.join(if self.lab.enabled {
            "lab-tmp"
        } else if windows {
            "temp"
        } else {
            "tmp"
        });
        if windows {
            crate::native_writer_sandbox::windows_uv(&mut command, directory, &temporary)?;
        }
        let output_directory = self.output_directory();
        self.prepare_output_directory(directory, &output_directory)?;
        command.env("PLANGRAPH_OUTPUT_DIR", &output_directory);
        command.env(
            "PG_WRITER_PLAN_ITEMS",
            serde_json::to_string(&context::item_keys(&self.brief)).map_err(|e| e.to_string())?,
        );
        if !self.lab.enabled {
            create_directory(directory, &temporary)
                .map_err(|error| format!("writer temp directory: {error}"))?;
            command.env("TMPDIR", &temporary);
            let home = std::env::home_dir().unwrap_or_default();
            if let Some(path) = pg_spawnd::uv_guard::project_environment(&self.cwd, &home)? {
                create_directory(&home, &path)
                    .map_err(|error| format!("uv project environment: {error}"))?;
                command.env(pg_spawnd::uv_guard::PROJECT_ENV, &path);
                roots.push(path);
            }
        }
        session::language_env(self, &mut command, directory);
        if let Some(words) = review::scrub_words() {
            command.env("PLANGRAPH_SCRUB_WORDS", words);
        }

        let settings = pg_worker_core::rust_build::RustBuild::current();
        let running = pg_worker_core::cargo_pool::busy_slots(&pin.primary).unwrap_or(1);
        let jobs = settings.jobs(pg_worker_core::cargo_pool::host_cores(), running);
        command.current_dir(&self.cwd);
        settings.apply(&mut command, jobs);
        command
            .env("PLANGRAPH_CARGO_TARGET_DIR", &pin.primary)
            .env("CARGO_TARGET_DIR", cargo_target)
            .env("CARGO_BUILD_BUILD_DIR", cargo_target);
        interpreter::protect_admissions(
            &self.state,
            roots
                .iter()
                .map(PathBuf::as_path)
                .chain([self.cwd.as_path()]),
        )?;
        let mut sandbox =
            crate::native_writer_sandbox::sandbox_args(&roots).map_err(|e| e.to_string())?;
        sandbox.extend([
            "-c".into(),
            "sandbox_workspace_write.exclude_slash_tmp=true".into(),
            "-c".into(),
            "sandbox_workspace_write.exclude_tmpdir_env_var=true".into(),
        ]);
        let probe = match invocation {
            WriterInvocation::Turn(session) => {
                // Exec-level flags also apply when the saved session predates the current roots.
                command.arg("exec").arg("--cd").arg(&self.cwd);
                command.arg("--add-dir").arg(&git_dirs[1]);
                if git_dirs[0] != git_dirs[1] {
                    command.arg("--add-dir").arg(&git_dirs[0]);
                }
                if let Some(id) = session {
                    command.args(["resume", id]);
                }
                command
                    .args(["--json"])
                    .args(model_args(&self.effort))
                    .args(["-c", "approval_policy=never"])
                    .args(sandbox)
                    .arg("-o")
                    .arg(if self.lab.enabled {
                        temporary.join("native.last")
                    } else {
                        directory.join("native.last")
                    })
                    .arg("-");
                None
            }
            WriterInvocation::WriteProbe(executable) => {
                command
                    .arg("sandbox")
                    .args(sandbox)
                    .args(["-c", "approval_policy=never", "--"])
                    .arg(executable)
                    .arg("--child-check-writes");
                preflight::write_probe_args(
                    &mut command,
                    &git_dirs,
                    cargo_target,
                    &temporary,
                    self.lab.enabled,
                );
                Some(executable)
            }
        };
        if self.lab.enabled {
            roots.push(output_directory);
            return self.lab_writer_command(
                command,
                roots,
                directory,
                cargo_target,
                &temporary,
                probe,
            );
        }
        Ok(command)
    }
    /// Scan the actual head diff for cross-language test references.
    fn tests_for_head(&self, base: &str, head: &str) -> Result<(Vec<String>, bool), String> {
        let paths = self.committed_paths(base, head)?;
        let paths: Vec<_> = paths.iter().map(String::as_str).collect();
        let record = crate::records::read_record_file(&self.record_path).unwrap_or(Value::Null);
        let python = self.review_python(&record)?;
        Ok((
            self.named_tests(python.as_ref(), &self.cwd, &paths)?,
            crate::review_test_evidence::keeper_change(paths.iter().copied()),
        ))
    }

    /// Refuse omitted tests on branches whose writer brief declares its inventory.
    fn check_writer_test_inventory(&self, head: &str) -> Result<(), String> {
        if pg_spawnd::batch_writer_brief::has_test_inventory(&self.brief) {
            let (required, _) = self.tests_for_head(&self.base_pin(), head)?;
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
    fn disk_sample(source: &Path) -> Result<DiskSample, String> {
        for path in source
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
        Err(format!("filesystem unavailable at {}", source.display()))
    }
    /// Sample the worktree or its nearest existing parent before creation.
    fn worktree_free(&self) -> Result<DiskSample, String> {
        Self::disk_sample(&self.cwd)
    }

    /// Sample both admitted filesystems and retain the path of the smaller reading.
    fn free(&self) -> Result<DiskSample, String> {
        let pin = self.cargo_build()?;
        let checkout = self.worktree_free()?;
        let build_path = self
            .cargo_slot
            .get()
            .map(|slot| slot.target.path.as_path())
            .or(pin.mount.as_deref())
            .unwrap_or(&pin.primary);
        let build = Self::disk_sample(build_path)?;
        Ok(if checkout.bytes <= build.bytes {
            checkout
        } else {
            build
        })
    }
    /// Run the local check path used by the writer and local fixtures.
    fn fast_checks_with_scrub(
        &mut self,
        head: &str,
        scrub: Option<&Path>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.fast_checks_with_scrub_at(head, scrub, &Value::Null)
    }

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
                // The owned-worktree command leases the check slot and passes it to its child.
                let mut command = self.fast_checks_command()?;
                if let Some(previous) = previous {
                    command.env("PG_FAST_CHECK_PREVIOUS_RED", previous);
                } else {
                    command.env_remove("PG_FAST_CHECK_PREVIOUS_RED");
                }
                check_host::run_local_check(command.current_dir(&self.cwd), std::time::Duration::from_secs(1200))?
            }
        };
        let [stdout, stderr] = [&shared.stdout, &shared.stderr].map(|bytes| String::from_utf8_lossy(bytes));
        let block = format!("== plangraph fast-checks --owned-worktree ({})\nstdout:\n{stdout}{}stderr:\n{stderr}",
            shared.status, if stdout.ends_with('\n') { "" } else { "\n" });
        log.push_str(&block);
        pg_worker_core::run::record_io::atomic_write_private(&stamp.with_extension("log"), log.as_bytes())?;
        if remote.is_some() && !shared.status.success() {
            let exit = stdout.lines()
                .filter_map(|line| line.strip_prefix("== rc="))
                .next_back()
                .and_then(|code| code.parse().ok());
            if let Some(error) = check_busy_error(exit, &block) {
                return Err(error.into());
            }
        }
        if let Some(error) = shared_check_error(&shared.status, &block) {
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

/// Validate the exact-head receipt while allowing the native report's appended skip inventory.
fn stamp_is_green(path: &Path, head: &str) -> bool {
    fs::read_to_string(path).is_ok_and(|text| {
        pg_worker_core::fast_check_stamp::text_is_green(receipt_text(&text), head)
    })
}

/// Thread-local stand-ins for one test that drives the real `Actions` against a fake writer
/// turn and review seat. Nothing is installed by default, so other tests use the real path.
#[cfg(test)]
#[path = "native_writer_host_seams.rs"]
pub(super) mod test_seam;

#[path = "native_writer_host_driver.rs"]
mod driver;

impl Host {
    /// Publish a writer record and project it into work-copy and ledger state.
    fn save_with_observer(
        &mut self,
        record: &Value,
        observe: impl FnOnce(&Self, bool) -> Result<(), String>,
    ) -> Result<(), String> {
        let mut record = record.clone();
        #[cfg(not(test))]
        if let Some(pin) = &self.admitted_review_python {
            record["review_python"] = json!(pin);
        }
        record
            .as_object_mut()
            .ok_or("invalid writer record")?
            .remove("work_copy_observation_error");
        if let Ok(saved) = commands::read_record(&self.record_path) {
            if let Some(target) = publication::admitted_push_ref(&saved) {
                record["admitted_push_ref"] = json!(target);
            }
            let publication = &saved["push_publication"];
            if publication.is_object()
                && saved["push_publication_generation"] == record["push_publication_generation"]
                && publication["authority"]["session"] == record["session_id"]
                && (publication["authority"]["head"] == record["final_head"]
                    || publication["authority"]["head"] == record["push_pending"])
            {
                record["push_publication"] = publication.clone();
            }
        }
        if let Some(target) = self
            .push_ref
            .as_deref()
            .filter(|_| record["admitted_push_ref"].is_null())
        {
            record["admitted_push_ref"] = json!(target);
        }
        if let Some(directory) = self.record_path.parent() {
            crate::native_steer::project_admissions(directory, &mut record)?;
            let output = self.output_directory();
            record["output_dir"] = json!(output);
            if record["ended"].is_number() {
                let exported = self.validate_outputs(&json!({})).and_then(|()| {
                    outputs::export(
                        &output,
                        directory,
                        record["resume_number"].as_u64().unwrap_or(0),
                    )
                    .map_err(|error| error.to_string())
                });
                match exported {
                    Ok(Some(destination)) => record["output_export"] = json!(destination),
                    Ok(None) => {}
                    Err(error) => record["output_export_error"] = json!(error),
                }
            }
        }
        record["cwd"] = json!(self.cwd);
        record["review_dir"] = json!(self.reviews);
        self.bind_writer_artifact_paths(&mut record);
        if let Some(lease) = self.cargo_slot.get() {
            record["cargo_slot"] =
                json!({"index": lease.target.slot_index, "target": lease.target.path});
        }
        if record["plan"]["effort"].is_object() {
            record["attempt_capture"] = json!(1);
        }
        lifecycle::publish(&self.state, &self.record_path, &record).map_err(|e| e.to_string())?;
        let work_copy = if record["gitconfig_gate_failure"].is_null() {
            observe(self, record["ended"].is_number())
        } else {
            Ok(())
        };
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
        }
        if let Err(error) = &work_copy {
            record["work_copy_observation_error"] = json!(pg_worker_core::redact::redact(error));
        }
        if ledger.is_err() || work_copy.is_err() {
            lifecycle::publish(&self.state, &self.record_path, &record)
                .map_err(|e| e.to_string())?;
        }
        ledger
    }
}
#[path = "native_writer_commands.rs"]
mod commands;
pub(crate) use commands::{execute, resume, resume_saved};
pub(crate) use interpreter::{admit_review_python, configured_review_python};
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
#[path = "native_writer_drops.rs"]
mod drops;
#[path = "native_writer_preflight.rs"]
pub(crate) mod preflight;
#[path = "native_writer_publication.rs"]
mod publication;
pub(crate) use publication::admitted_push_ref;
#[path = "native_writer_review.rs"]
mod review;
#[path = "native_writer_review_group.rs"]
pub(crate) mod review_group;
#[path = "native_writer_review_part_join.rs"]
mod review_part_join;
#[path = "native_writer_review_route.rs"]
pub(crate) mod review_route;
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

#[cfg(all(test, unix))]
pub(crate) use base_tests::check_host_publication_retry;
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

#[cfg(test)]
#[path = "native_writer_gitconfig_tests.rs"]
mod gitconfig_tests;

#[cfg(test)]
#[path = "native_writer_recovery_tests.rs"]
mod recovery_tests;

#[cfg(all(test, unix))]
#[path = "native_writer_review_progress_tests.rs"]
mod review_progress_tests;

#[path = "native_writer_slices.rs"]
mod slices;

#[path = "native_writer_check_host.rs"]
mod check_host;

#[path = "native_writer_worktree.rs"]
pub(crate) mod worktree;
use check_host::transported_receipt;
