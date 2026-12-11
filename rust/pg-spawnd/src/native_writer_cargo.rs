//! The native writer's exclusive target for its turns, fast checks and push.
use super::{Host, Placement, PIN_ENV};
use pg_worker_core::{cargo_cache, cargo_pool};
use std::{io, path::Path, process::Command, time::Duration};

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
    /// Queue at the first build entry point and retain the same lease through later rounds.
    pub(super) fn cargo_slot(&self, pin: &Placement) -> Result<&cargo_pool::SlotLease, String> {
        if let Some(slot) = self.cargo_slot.get() {
            return Ok(slot);
        }
        self.lease_cargo_slot(pin, cargo_pool::configured_slot_count(&pin.primary))
    }

    /// Wait for an exclusive hold within the admitted pool.
    pub(super) fn lease_cargo_slot(
        &self,
        pin: &Placement,
        count: usize,
    ) -> Result<&cargo_pool::SlotLease, String> {
        let checkout = self.cwd.canonicalize().map_err(|error| error.to_string())?;
        let pool = cargo_pool::pool_root(&pin.primary).map_err(|error| error.to_string())?;
        let slots =
            cargo_pool::pool_slots(&pin.primary, count).map_err(|error| error.to_string())?;
        for path in slots.iter().chain(std::iter::once(&pool)) {
            cargo_cache::require_writer_target(&checkout, Some(path.as_os_str()), path)
                .map_err(|error| error.to_string())?;
            if path.is_symlink() {
                return Err("native writer cargo pool slot is a symlink".into());
            }
        }
        #[cfg(target_os = "linux")]
        let mount = cargo_cache::BuildMount::open(pin).map_err(|error| error.to_string())?;
        let mut hygiene = pg_worker_core::disk_hygiene::Report::default();
        if let Err(error) = cargo_pool::enforce_pool(
            &pin.primary,
            cargo_pool::configured_cap_bytes(),
            true,
            &mut hygiene,
        ) {
            eprintln!(
                "native writer {} could not trim idle Cargo slots: {error}",
                self.run_id
            );
        }
        let mut waiting = false;
        loop {
            pin.revalidate().map_err(|error| error.to_string())?;
            let directory = |path: &Path| {
                #[cfg(target_os = "linux")]
                if let Some(mount) = mount.as_ref() {
                    return mount.directory(path).map(Some);
                }
                std::fs::create_dir_all(path)?;
                Ok(None)
            };
            match cargo_pool::acquire_slot_with(
                &pin.primary,
                count,
                &self.run_id,
                Some(&self.state),
                directory,
            ) {
                Ok(slot) => {
                    eprintln!(
                        "native writer {} leased Cargo slot {}",
                        self.run_id, slot.slot_index
                    );
                    return Ok(self.cargo_slot.get_or_init(|| slot));
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    if !waiting {
                        eprintln!(
                            "native writer {} waiting for a Cargo slot: {error}",
                            self.run_id
                        );
                        for (index, holder) in cargo_pool::slot_holders(&pin.primary, count)
                            .unwrap_or_default()
                            .into_iter()
                            .filter_map(|(index, holder)| Some((index, holder?)))
                        {
                            eprintln!(
                                "Cargo slot {index} held by {} (pid {})",
                                holder.run_id, holder.pid
                            );
                        }
                        waiting = true;
                    }
                    std::thread::sleep(Duration::from_millis(200));
                }
                Err(error) => return Err(error.to_string()),
            }
        }
    }
    /// Propagate the reserved target and its pool admission.
    pub(super) fn apply_cargo_build(&self, command: &mut Command) -> Result<(), String> {
        let pin = self.cargo_build()?;
        let slot = &self.cargo_slot(&pin)?.path;
        configure_build(command, &pin, slot)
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
            .args(["fast-checks", "--owned-worktree"])
            .env("PLANGRAPH_STATE_DIR", &self.state)
            .env("PG_FAST_CHECK_RUN_ID", &self.run_id)
            .env("PG_NATIVE_AFFECTED_SERIAL_RETRY", "1")
            // A busy pool is a queue, not a failed check: the longest wait the checks accept.
            .env("PG_FAST_CHECK_SLOT_WAIT_S", "7200");
        self.apply_cargo_build(&mut command)?;
        Ok(command)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::super::sandbox_tests::fixture_host;
    use super::*;
    use serde_json::json;
    use std::{fs, path::PathBuf};

    #[test]
    fn concurrent_writers_keep_distinct_slots_for_turns_and_checks() {
        use pg_worker_core::{cargo_build_target::Placement, cargo_cache};

        let pool = tempfile::tempdir().unwrap();
        let first_run = tempfile::tempdir().unwrap();
        let second_run = tempfile::tempdir().unwrap();
        let (first, _, _) = fixture_host(&first_run);
        let (second, _, _) = fixture_host(&second_run);
        let pin = Placement::legacy(pool.path().join("target"));
        let writer_target = |host: &Host, session| {
            let turn = host
                .writer_command("codex", session, host.record_path.parent().unwrap())
                .unwrap();
            let (_, target) = turn
                .get_envs()
                .find(|(key, _)| *key == "CARGO_TARGET_DIR")
                .unwrap();
            PathBuf::from(target.unwrap())
        };
        for host in [&first, &second] {
            fs::create_dir(host.record_path.parent().unwrap()).unwrap();
            fs::write(&host.record_path, json!({"cargo_build":pin}).to_string()).unwrap();
        }
        first.lease_cargo_slot(&pin, 2).unwrap();
        second.lease_cargo_slot(&pin, 2).unwrap();
        let a = writer_target(&first, None);
        let b = writer_target(&second, None);
        assert_ne!(a, b);
        assert_eq!(writer_target(&first, Some("session")), a);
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
    fn a_writer_queues_until_its_only_slot_is_released() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _, _) = fixture_host(&dir);
        let pin = Placement::legacy(dir.path().join("target"));
        let hold = cargo_pool::acquire_slot(&pin.primary, 1, "run-first", None).unwrap();
        std::thread::scope(|threads| {
            let (finished, receipt) = std::sync::mpsc::channel();
            let primary = pin.primary.clone();
            let child = threads.spawn(move || {
                let slot = host.lease_cargo_slot(&pin, 1).unwrap();
                finished
                    .send((slot.path.clone(), slot.exclusive()))
                    .unwrap();
            });
            let while_held = receipt.recv_timeout(Duration::from_millis(50));
            drop(hold);
            assert_eq!(while_held, Err(std::sync::mpsc::RecvTimeoutError::Timeout));
            assert_eq!(
                receipt.recv_timeout(Duration::from_secs(5)).unwrap(),
                (primary, true)
            );
            child.join().unwrap();
        });
    }

    #[test]
    fn a_crashed_writers_slot_can_be_leased_again() {
        use std::io::{BufRead, BufReader, Write};
        use std::process::Stdio;

        const FIXTURE: &str = "PG_FIXTURE_CRASHED_WRITER_POOL";
        if let Some(pool) = std::env::var_os(FIXTURE) {
            let run = tempfile::tempdir_in(&pool).unwrap();
            let (host, _, _) = fixture_host(&run);
            let pin = Placement::legacy(PathBuf::from(pool).join("target"));
            host.lease_cargo_slot(&pin, 1).unwrap();
            println!("writer slot ready");
            std::io::stdout().flush().unwrap();
            std::thread::park();
            return;
        }
        let pool = tempfile::tempdir().unwrap();
        let name = std::thread::current();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name.name().unwrap(), "--nocapture"])
            .env(FIXTURE, pool.path())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let ready = BufReader::new(child.stdout.take().unwrap())
            .lines()
            .any(|line| line.unwrap() == "writer slot ready");
        let primary = pool.path().join("target");
        let before = cargo_cache::try_exclusive_lease(&primary);
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(ready);
        assert!(before.unwrap().is_none());
        let next = cargo_pool::acquire_slot(&primary, 1, "run-next", None).unwrap();
        assert_eq!(
            cargo_pool::slot_lease(&primary, &next.path)
                .unwrap()
                .unwrap()
                .1
                .run_id,
            "run-next"
        );
    }
}
