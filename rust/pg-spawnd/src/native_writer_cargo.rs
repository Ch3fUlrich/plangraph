//! The native writer's exclusive target and build-mount handoff for checks and push.
use super::{Host, Placement, PIN_ENV};
use pg_worker_core::{
    cargo_build_target::native_directory, cargo_cache, cargo_pool, cargo_run_target,
    redact::redacted_tail,
};
use std::{
    io,
    path::Path,
    process::{Command, Output},
    time::Duration,
};

/// Hold a private reusable target independently of the host-wide build slot.
pub(super) struct WriterTarget {
    pub(super) target: cargo_pool::SlotLease,
    pub(super) place: std::cell::RefCell<Option<cargo_pool::SlotLease>>,
}

/// Give each planned Clippy package its own command without changing its flags.
fn pre_review_lint_commands(command: &str) -> Vec<Vec<&str>> {
    let args: Vec<_> = command.split_ascii_whitespace().collect();
    if args.first() != Some(&"clippy") {
        return vec![args];
    }
    let separator = args.iter().position(|arg| *arg == "--");
    let (cargo_args, tool_args) = args.split_at(separator.unwrap_or(args.len()));
    let mut options = Vec::new();
    let mut packages = Vec::new();
    let mut cargo_args = cargo_args.iter().copied();
    while let Some(arg) = cargo_args.next() {
        if arg == "-p" {
            let Some(package) = cargo_args.next() else {
                return vec![args];
            };
            packages.push(package);
        } else {
            options.push(arg);
        }
    }
    if packages.len() < 2 {
        return vec![args];
    }
    packages
        .into_iter()
        .map(|package| {
            options
                .iter()
                .copied()
                .chain(["-p", package])
                .chain(tool_args.iter().copied())
                .collect()
        })
        .collect()
}

/// Run an admitted pre-review Cargo command and report its result.
fn run_pre_review_lint(
    cargo: &mut Command,
    command: &str,
    capture: impl FnOnce(&mut Command, Duration) -> io::Result<Output>,
) -> Result<(), String> {
    let budget = Duration::from_secs(900);
    let output = capture(cargo, budget).map_err(|error| {
        if error.kind() == io::ErrorKind::TimedOut {
            format!(
                "cargo {command} timed out after {} seconds",
                budget.as_secs()
            )
        } else {
            format!("cargo {command}: {error}")
        }
    })?;
    if output.status.success() {
        return Ok(());
    }
    Err(format!(
        "cargo {command} exited {}: {}\n{}",
        output.status,
        redacted_tail(&String::from_utf8_lossy(&output.stdout), 40, 16 * 1024),
        redacted_tail(&String::from_utf8_lossy(&output.stderr), 40, 16 * 1024)
    ))
}

/// Preserve the pool admission and set both Cargo directories to the selected target.
pub(super) fn configure_build(
    command: &mut Command,
    pin: &Placement,
    target: &Path,
) -> Result<(), String> {
    command
        .env(
            PIN_ENV,
            serde_json::to_string(pin).map_err(|error| error.to_string())?,
        )
        .env("CARGO_TARGET_DIR", target)
        .env("CARGO_BUILD_BUILD_DIR", target);
    Ok(())
}

impl Host {
    /// Take the run's own warm target at the first build entry point and keep it for every later
    /// round and for a resume. It never waits: no idle pool slot to seed from means a cold start.
    pub(super) fn cargo_slot(&self, pin: &Placement) -> Result<&cargo_pool::SlotLease, String> {
        if let Some(slot) = self.cargo_slot.get() {
            return Ok(&slot.target);
        }
        self.lease_cargo_slot(pin)
    }

    pub(super) fn lease_cargo_slot(
        &self,
        pin: &Placement,
    ) -> Result<&cargo_pool::SlotLease, String> {
        let checkout = self.cwd.canonicalize().map_err(|error| error.to_string())?;
        pin.revalidate().map_err(|error| error.to_string())?;
        let original_pool =
            cargo_pool::pool_root(&pin.primary).map_err(|error| error.to_string())?;
        let pool = native_directory(&original_pool).map_err(|error| error.to_string())?;
        let candidate = cargo_run_target::run_target_path(&pin.primary, &self.run_id)
            .map_err(|error| error.to_string())?;
        let target = native_directory(&pool.join(candidate.file_name().expect("run target name")))
            .map_err(|error| error.to_string())?;
        for path in [&target, &pool] {
            let canonical =
                cargo_cache::require_writer_target(&checkout, Some(path.as_os_str()), path)
                    .map_err(|error| error.to_string())?;
            if canonical != *path {
                return Err("native writer Cargo directory has a symlink ancestor".into());
            }
        }
        let prepare_primary = || {
            let primary = native_directory(&pin.primary)?;
            prepare_directory(&checkout, pin, &primary)
        };
        prepare_primary().map_err(|error| {
            format!(
                "cannot prepare primary Cargo target {}: {error}",
                pin.primary.display()
            )
        })?;
        // The pool trim below must find this run's target freshly used, not idle since its last turn.
        cargo_run_target::touch_run_target(&target);
        let mut hygiene = pg_worker_core::disk_hygiene::Report::default();
        if let Err(error) = cargo_pool::enforce_pool(
            &pin.primary,
            cargo_pool::configured_cap_bytes(),
            Some(&self.state),
            true,
            &mut hygiene,
        ) {
            eprintln!(
                "native writer {} could not trim idle Cargo targets: {error}",
                self.run_id
            );
        }
        pin.revalidate().map_err(|error| error.to_string())?;
        // A seed copy may use what is free beyond the start floor.
        let budget = self
            .free()
            .map(|sample| {
                sample
                    .bytes
                    .saturating_sub(super::native_writer::DISK_FLOOR_GB << 30)
            })
            .unwrap_or(0);
        let lease =
            cargo_run_target::acquire_at(&pin.primary, &pool, &target, &self.run_id, budget)
                .map_err(|error| error.to_string())?;
        eprintln!(
            "native writer {} took its Cargo target {}",
            self.run_id,
            lease.path.display()
        );
        Ok(&self
            .cargo_slot
            .get_or_init(|| WriterTarget {
                target: lease,
                place: Default::default(),
            })
            .target)
    }

    /// Ensure the leased directory exists on the host before passing it to a writer sandbox.
    pub(super) fn prepare_turn_target(&self, pin: &Placement) -> Result<&Path, String> {
        let target = &self.cargo_slot(pin)?.path;
        let pool = target
            .parent()
            .ok_or("native writer Cargo pool is missing")?;
        if !pool.symlink_metadata().is_ok_and(|meta| meta.is_dir()) || target.is_symlink() {
            return Err("native writer Cargo pool or target is not a real directory".into());
        }
        prepare_directory(&self.cwd, pin, target).map_err(|error| {
            format!(
                "cannot prepare writer Cargo target {}: {error}",
                target.display()
            )
        })?;
        Ok(target)
    }

    /// Release the lease after writer work and reclaim its target at terminal exit.
    pub(super) fn end_cargo_target(&mut self, terminal: bool) {
        let Some(slot) = self.cargo_slot.take() else {
            return;
        };
        let lease = slot.target;
        if !terminal {
            cargo_run_target::touch_run_target(&lease.path);
            return;
        }
        match cargo_run_target::reclaim_run_target_for(lease, Some(&self.repo), Some(&self.state)) {
            Ok(true) => {}
            Ok(false) => eprintln!("native writer {} Cargo target still in use", self.run_id),
            Err(error) => eprintln!(
                "native writer {} could not remove its Cargo target: {error}",
                self.run_id
            ),
        }
    }
    /// Hold one of the existing pool slots for active builds on the admitted work disk.
    pub(super) fn claim_build_place(
        &self,
        pin: &Placement,
    ) -> Result<cargo_pool::SlotLease, String> {
        self.claim_build_slot(pin, cargo_pool::configured_slot_count(&pin.primary))
    }

    /// Acquire one slot using a measured pool size and validate every candidate path.
    fn claim_build_slot(
        &self,
        pin: &Placement,
        count: usize,
    ) -> Result<cargo_pool::SlotLease, String> {
        let checkout = self.cwd.canonicalize().map_err(|error| error.to_string())?;
        let directory = |path: &Path| {
            pin.revalidate()?;
            let path = native_directory(path)?;
            let checked =
                cargo_cache::require_writer_target(&checkout, Some(path.as_os_str()), &path)?;
            if checked != path {
                return Err(io::Error::other("Cargo build slot is a symlink"));
            }
            #[cfg(target_os = "linux")]
            if let Some(mount) = cargo_cache::BuildMount::open(pin)? {
                return mount.directory(&path).map(Some);
            }
            std::fs::create_dir_all(path)?;
            Ok(None)
        };
        cargo_pool::acquire_slot_with(
            &pin.primary,
            count,
            &self.run_id,
            Some(&self.state),
            directory,
        )
        .map_err(|error| {
            if error.kind() == io::ErrorKind::WouldBlock {
                format!("{}: {error}", super::native_writer::FAST_CHECKS_BUSY)
            } else {
                format!("Cargo build admission: {error}")
            }
        })
    }

    /// Apply the writer's target and shared build settings to a direct Cargo command.
    pub(super) fn apply_cargo_build(&self, command: &mut Command) -> Result<(), String> {
        let pin = self.apply_cargo_target(command)?;
        cargo_pool::configure_build_command(
            command,
            &pin.primary,
            cargo_pool::host_cores(),
            None,
            pg_worker_core::rust_build::BuildMode::Writer,
        )
        .map_err(|error| error.to_string())
    }

    /// Propagate the reservation so child drivers can configure their own Cargo commands.
    pub(super) fn apply_cargo_target(&self, command: &mut Command) -> Result<Placement, String> {
        let pin = self.cargo_build()?;
        let slot = &self.cargo_slot(&pin)?.path;
        configure_build(command, &pin, slot)?;
        Ok(pin)
    }

    /// List the paths in the committed head delta, including both sides of renames.
    pub(super) fn committed_paths(&self, base: &str, head: &str) -> Result<Vec<String>, String> {
        let diff = Self::listing_in(self.command("git").current_dir(&self.cwd).args([
            "diff",
            "--name-only",
            "--no-renames",
            "-z",
            &format!("{base}...{head}"),
            "--",
        ]))?;
        Ok(diff.split_terminator('\0').map(str::to_owned).collect())
    }

    /// Run the committed head's format and lint steps in the writer's reserved slot.
    pub(super) fn pre_review_lints(&self) -> Result<(), String> {
        self.pre_review_lints_with(|command, budget| {
            pg_worker_core::host_command::isolate_git(command);
            pg_worker_core::host_command::capture_task(command, budget)
        })
    }

    /// Run each planned Cargo step with the admitted target and a bounded subprocess.
    fn pre_review_lints_with(
        &self,
        mut run_lint: impl FnMut(&mut Command, Duration) -> io::Result<Output>,
    ) -> Result<(), String> {
        if !self.cwd.join("rust/Cargo.toml").is_file()
            || ![
                "tools/ci_select.py",
                pg_worker_core::check_role::CI_POLICY_SOURCE,
            ]
            .iter()
            .any(|path| self.cwd.join(path).is_file())
        {
            return Ok(());
        }
        let base = self.base_pin();
        let paths = self.committed_paths(&base, "HEAD")?;
        let plan = super::output(
            self.command("plangraph")
                .args(["fast-checks", "--plan", "--base", &base, "--files"])
                .args(paths)
                .current_dir(&self.cwd),
        )?;
        let mut place = None;
        for args in plan
            .lines()
            .filter_map(|line| {
                let (label, args) = line.split_once(": cargo ")?;
                let verb = label.rsplit_once('/')?.1;
                (matches!(verb, "fmt" | "clippy")
                    && args.split_ascii_whitespace().next() == Some(verb))
                .then_some(args)
            })
            .flat_map(pre_review_lint_commands)
        {
            let mut lint = self.command("cargo");
            lint.args(&args).current_dir(&self.cwd);
            self.apply_cargo_build(&mut lint)?;
            if place.is_none() {
                place = Some(self.claim_build_place(&self.cargo_build()?)?);
            }
            run_pre_review_lint(&mut lint, &args.join(" "), &mut run_lint)?;
        }
        Ok(())
    }

    /// Construct the owned fast-check command with the writer's admitted build mount.
    pub(super) fn fast_checks_command(&self) -> Result<Command, String> {
        #[cfg(test)]
        if let Some(argv) = &self.fast_checks_stand_in {
            let mut command = self.command(&argv[0]);
            command
                .args(&argv[1..])
                .env(super::review_tests::STAND_IN_MARKER, "1");
            let pin = self.cargo_build()?;
            configure_build(&mut command, &pin, &pin.primary)?;
            return Ok(command);
        }
        let mut command = self.command("plangraph");
        command
            .args([
                "fast-checks",
                "--owned-worktree",
                "--retry-unchanged",
                "--retry-base",
            ])
            .arg(self.base_pin())
            .env("PLANGRAPH_STATE_DIR", &self.state)
            .env("PG_FAST_CHECK_RUN_ID", &self.run_id)
            .env(
                pg_worker_core::run::record::HELPER_OWNER_ENV,
                &self.record_path,
            )
            .env_remove("PG_FAST_CHECK_SLOT_WAIT_S");
        self.apply_cargo_target(&mut command)?;
        Ok(command)
    }
}

/// Prepare a Cargo directory without following a replacement mount or overlapping the checkout.
fn prepare_directory(checkout: &Path, pin: &Placement, path: &Path) -> std::io::Result<()> {
    let directory = cargo_cache::require_writer_target(checkout, Some(path.as_os_str()), path)?;
    if directory != path {
        return Err(std::io::Error::other(
            "selected Cargo directory changed after admission",
        ));
    }
    #[cfg(target_os = "linux")]
    if let Some(mount) = cargo_cache::BuildMount::open(pin)? {
        if pin
            .mount
            .as_ref()
            .is_some_and(|root| path.starts_with(root))
        {
            return mount.directory(path).map(drop);
        }
        if path.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
            return Ok(());
        }
        return Err(std::io::Error::other(
            "relocated Cargo directory disappeared",
        ));
    }
    #[cfg(not(target_os = "linux"))]
    pin.revalidate()?;
    std::fs::create_dir_all(directory)
}

#[cfg(all(test, unix))]
#[path = "native_writer_cargo_tests.rs"]
mod tests;

/// Keep the pre-review lint deadline and writer effort instructions in sync.
#[test]
fn alpha_regression_writer_docs_match_native_admission() {
    let docs = include_str!("../../../docs/native-codex-writer.md");
    assert!(docs.contains("has fifteen minutes to lint"));
    assert!(docs.contains(&format!("Omit the field to use `{}`", super::WRITER_EFFORT)));
    assert!(docs.contains(&format!(
        "omit `effort`, include `{}`",
        super::WRITER_EFFORT
    )));
}
