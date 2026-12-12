//! The native writer's exclusive target for its turns, fast checks and push.
use super::{Host, Placement, PIN_ENV};
use pg_worker_core::{cargo_cache, cargo_pool, cargo_run_target};
use std::{path::Path, process::Command, time::Duration};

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
            return Ok(slot);
        }
        self.lease_cargo_slot(pin)
    }

    pub(super) fn lease_cargo_slot(
        &self,
        pin: &Placement,
    ) -> Result<&cargo_pool::SlotLease, String> {
        let checkout = self.cwd.canonicalize().map_err(|error| error.to_string())?;
        let pool = cargo_pool::pool_root(&pin.primary).map_err(|error| error.to_string())?;
        let target = cargo_run_target::run_target_path(&pin.primary, &self.run_id)
            .map_err(|error| error.to_string())?;
        for path in [&target, &pool] {
            cargo_cache::require_writer_target(&checkout, Some(path.as_os_str()), path)
                .map_err(|error| error.to_string())?;
            if path.is_symlink() {
                return Err("native writer cargo target is a symlink".into());
            }
        }
        prepare_directory(&checkout, pin, &pin.primary).map_err(|error| {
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
            .map(|gb| gb.saturating_sub(super::native_writer::DISK_FLOOR_GB) << 30)
            .unwrap_or(0);
        let lease = cargo_run_target::acquire_run_target(&pin.primary, &self.run_id, budget)
            .map_err(|error| error.to_string())?;
        eprintln!(
            "native writer {} took its Cargo target {}",
            self.run_id,
            lease.path.display()
        );
        Ok(self.cargo_slot.get_or_init(|| lease))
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
        let Some(lease) = self.cargo_slot.take() else {
            return;
        };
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
    /// Apply the writer's target and shared build settings to a direct Cargo command.
    pub(super) fn apply_cargo_build(&self, command: &mut Command) -> Result<(), String> {
        let pin = self.apply_cargo_target(command)?;
        cargo_pool::configure_build_command(command, &pin.primary, cargo_pool::host_cores(), None)
            .map_err(|error| error.to_string())
    }

    /// Propagate the reservation so child drivers can configure their own Cargo commands.
    pub(super) fn apply_cargo_target(&self, command: &mut Command) -> Result<Placement, String> {
        let pin = self.cargo_build()?;
        let slot = &self.cargo_slot(&pin)?.path;
        configure_build(command, &pin, slot)?;
        Ok(pin)
    }

    /// Run the format and lint steps from the shared affected plan in the writer's reserved slot.
    pub(super) fn pre_review_lints(&self) -> Result<(), String> {
        if !self.cwd.join("rust/Cargo.toml").is_file()
            || !self.cwd.join("tools/ci_select.py").is_file()
        {
            return Ok(());
        }
        let plan = super::output(
            self.command("plangraph")
                .args(["fast-checks", "--plan", "--base", &self.base_pin()])
                .current_dir(&self.cwd),
        )?;
        for command in plan.lines().filter_map(|line| {
            let (label, args) = line.split_once(": cargo ")?;
            let verb = label.rsplit_once('/')?.1;
            (matches!(verb, "fmt" | "clippy") && args.split_ascii_whitespace().next() == Some(verb))
                .then_some(args)
        }) {
            let mut lint = self.command("cargo");
            lint.args(command.split_ascii_whitespace())
                .current_dir(&self.cwd);
            self.apply_cargo_build(&mut lint)?;
            let (code, stdout, stderr) =
                crate::adapter::run_command(lint, Duration::from_secs(120))
                    .map_err(|error| error.into_error_data().message.into_owned())?;
            if code != 0 {
                return Err(format!(
                    "{command} exited {code}: {}\n{stderr}",
                    String::from_utf8_lossy(&stdout)
                ));
            }
        }
        Ok(())
    }

    /// Construct the owned fast-check command for the writer’s slot.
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
            // A busy pool is a queue, not a failed check: the longest wait the checks accept.
            .env("PG_FAST_CHECK_SLOT_WAIT_S", "7200");
        self.apply_cargo_target(&mut command)?;
        Ok(command)
    }
}

/// Prepare a Cargo directory without following a replacement mount or overlapping the checkout.
fn prepare_directory(checkout: &Path, pin: &Placement, path: &Path) -> std::io::Result<()> {
    let directory = cargo_cache::require_writer_target(checkout, Some(path.as_os_str()), path)?;
    #[cfg(target_os = "linux")]
    if let Some(mount) = cargo_cache::BuildMount::open(pin)? {
        return mount.directory(path).map(drop);
    }
    #[cfg(not(target_os = "linux"))]
    pin.revalidate()?;
    std::fs::create_dir_all(directory)
}

#[cfg(all(test, unix))]
mod tests {
    use super::super::sandbox_tests::fixture_host;
    use super::*;
    use serde_json::json;
    use std::{fs, path::PathBuf};

    fn target_of(host: &Host, session: Option<&str>) -> PathBuf {
        let turn = host
            .writer_command("codex", session, host.record_path.parent().unwrap())
            .unwrap();
        let (_, target) = turn
            .get_envs()
            .find(|(key, _)| *key == "CARGO_TARGET_DIR")
            .unwrap();
        PathBuf::from(target.unwrap())
    }

    fn pinned(host: &Host, pin: &Placement) {
        fs::create_dir_all(host.record_path.parent().unwrap()).unwrap();
        fs::write(&host.record_path, json!({"cargo_build":pin}).to_string()).unwrap();
    }

    #[test]
    fn writer_creates_missing_primary_before_configuring_the_sandbox() {
        let pool = tempfile::tempdir().unwrap();
        let run = tempfile::tempdir().unwrap();
        let (host, _, _) = fixture_host(&run);
        let pin = Placement::legacy(pool.path().join("cache/cargo-target"));
        pinned(&host, &pin);

        assert!(!pin.primary.exists());
        assert!(target_of(&host, None).is_dir());
        assert!(pin.primary.is_dir());
    }

    /// A retained lease must still produce a writable root for the next Codex sandbox.
    #[test]
    fn writer_recreates_its_missing_target_before_the_second_turn() {
        let run = tempfile::tempdir().unwrap();
        let (host, _, _) = fixture_host(&run);
        let target = target_of(&host, None);
        fs::remove_dir_all(&target).unwrap();

        assert_eq!(target_of(&host, Some("session")), target);
        assert!(target.is_dir());
        assert!(cargo_cache::try_exclusive_lease(&target).unwrap().is_none());
    }

    #[test]
    fn writer_refuses_before_taking_a_slot_when_the_primary_cannot_be_created() {
        let pool = tempfile::tempdir().unwrap();
        let run = tempfile::tempdir().unwrap();
        let (host, _, _) = fixture_host(&run);
        let pin = Placement::legacy(pool.path().join("cargo-target"));
        pinned(&host, &pin);
        fs::write(&pin.primary, "occupied").unwrap();

        let Err(error) = host.writer_command("codex", None, host.record_path.parent().unwrap())
        else {
            panic!("an occupied primary must refuse the launch");
        };
        assert!(error.contains("prepare primary Cargo target"), "{error}");
        assert!(error.contains("cargo-target"), "{error}");
        assert!(!cargo_pool::pool_root(&pin.primary).unwrap().exists());
    }

    #[test]
    fn pre_review_cargo_uses_the_shared_build_settings() {
        let run = tempfile::tempdir().unwrap();
        let (host, _, _) = fixture_host(&run);
        let settings = pg_worker_core::rust_build::RustBuild::current();
        let expected = settings.incremental_flag();
        let stale = if expected == "1" { "0" } else { "1" };
        let mut lint = Command::new("cargo");
        lint.env("CARGO_INCREMENTAL", stale)
            .env_remove("CARGO_BUILD_JOBS")
            .env_remove("RUST_TEST_THREADS");

        host.apply_cargo_build(&mut lint).unwrap();

        let setting = |name| {
            lint.get_envs()
                .find(|(key, _)| *key == name)
                .and_then(|(_, value)| value)
                .and_then(|value| value.to_str())
        };
        assert_eq!(setting("CARGO_INCREMENTAL"), Some(expected));
        let jobs = settings.jobs(cargo_pool::host_cores(), 1).to_string();
        assert_eq!(setting("CARGO_BUILD_JOBS"), Some(jobs.as_str()));
        assert_eq!(setting("RUST_TEST_THREADS"), Some(jobs.as_str()));
    }

    #[test]
    fn two_runs_get_two_targets_for_turns_and_checks_without_waiting() {
        let pool = tempfile::tempdir().unwrap();
        let first_run = tempfile::tempdir().unwrap();
        let second_run = tempfile::tempdir().unwrap();
        let (first, _, _) = fixture_host(&first_run);
        let (mut second, _, _) = fixture_host(&second_run);
        second.run_id = "run-second".into();
        let pin = Placement::legacy(pool.path().join("target"));
        for host in [&first, &second] {
            pinned(host, &pin);
        }
        let a = target_of(&first, None);
        let b = target_of(&second, None);
        assert_ne!(a, b);
        assert!(a.ends_with("run-sandbox") && b.ends_with("run-second"));
        assert_eq!(target_of(&first, Some("session")), a);
        let checks = first.fast_checks_command().unwrap();
        for name in ["CARGO_TARGET_DIR", "CARGO_BUILD_BUILD_DIR"] {
            assert!(checks
                .get_envs()
                .any(|(key, value)| key == name && value == Some(a.as_os_str())));
        }
        assert!(cargo_cache::try_exclusive_lease(&a).unwrap().is_none());
        drop(first);
        assert!(cargo_cache::try_exclusive_lease(&a).unwrap().is_some());
        assert!(cargo_cache::try_exclusive_lease(&b).unwrap().is_none());
    }

    #[test]
    fn a_resumed_run_gets_its_old_target_back_and_a_completed_run_removes_it() {
        let pool = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let pin = Placement::legacy(pool.path().join("target"));
        let (first, _, _) = fixture_host(&dir);
        pinned(&first, &pin);
        let target = target_of(&first, None);
        fs::write(target.join("compiled"), "warm").unwrap();
        drop(first);
        let again = tempfile::tempdir().unwrap();
        let (mut resumed, _, _) = fixture_host(&again);
        pinned(&resumed, &pin);
        assert_eq!(target_of(&resumed, Some("session")), target);
        assert_eq!(fs::read_to_string(target.join("compiled")).unwrap(), "warm");
        resumed.end_cargo_target(false);
        assert!(
            target.join("compiled").exists(),
            "an unfinished run keeps it"
        );
        assert_eq!(target_of(&resumed, None), target);
        resumed.end_cargo_target(true);
        assert!(!target.exists(), "a completed run removes it");
    }
}
