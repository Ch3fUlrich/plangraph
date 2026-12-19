//! Native writer driver operations on the admitted host.
use super::*;

impl Driver for Host {
    /// Query the shared ledger on the host that owns this writer.
    fn round_state(&self) -> Option<&Path> {
        Some(&self.state)
    }

    /// Keep the actual number of failed receipt steps, with one for a failed early gate.
    fn failed_check_count(&self, head: &str) -> u64 {
        pg_worker_core::worktree::fast_check_stamp(&self.cwd, head)
            .ok()
            .and_then(|path| fs::read_to_string(path).ok())
            .filter(|receipt| receipt.lines().next() == Some(&format!("head {head}")))
            .map_or(1, |receipt| {
                receipt
                    .lines()
                    .filter(|line| line.starts_with("check "))
                    .filter_map(|line| {
                        line.split_whitespace()
                            .nth(2)?
                            .strip_prefix("rc=")?
                            .parse::<i32>()
                            .ok()
                    })
                    .filter(|&rc| rc != 0)
                    .count()
                    .max(1) as u64
            })
    }

    /// Report the limiting filesystem and its available bytes.
    fn disk_free(&mut self) -> Result<DiskSample, String> {
        #[cfg(test)]
        if let Some(gib) = test_seam::disk_sample(self.cwd.is_dir()) {
            return Ok(DiskSample::fixture(gib));
        }
        self.free()
    }
    /// Confirm low readings before an admission refusal.
    fn check_disk_floor(&mut self, floor_gib: u64) -> Result<(), String> {
        #[cfg(test)]
        if test_seam::disk_samples_remaining().is_some() {
            return self.disk_free()?.require(floor_gib);
        }
        self.confirm_disk_floor(floor_gib, || self.free())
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
        // Preserve writer commits and bind a supervisor-created merge to the admitted items.
        let mut message = String::from("Merge origin/main into the native writer worktree\n\n");
        for key in self.gate_item_keys()? {
            message.push_str(&format!("Plan-Item: {key}\n"));
        }
        message.push_str(&format!(
            "Writer: codex/{WRITER_MODEL}-{} {}",
            self.effort, self.run_id
        ));
        self.git(&["merge", "--no-edit", "-m", &message, "origin/main"])?;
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
    /// Keep the supervisor and exact-head checkpoint when another run owns the resource.
    fn supports_capacity_wait(&self) -> bool {
        true
    }

    /// Bound each capacity poll and honor the owner-local cooperative stop.
    fn capacity_wait(&mut self, attempt: u32) -> Result<(), String> {
        crate::writer_control::check_stop(&self.record_path)?;
        #[cfg(test)]
        if test_seam::disk_samples_remaining().is_some() {
            return Ok(());
        }
        self.infra_wait(attempt.min(2));
        crate::writer_control::check_stop(&self.record_path)
    }

    fn prepare_turn(&mut self, record: &mut Value) -> Result<(), String> {
        #[cfg(test)]
        if test_seam::turn().is_some() {
            return Ok(());
        }
        if record["nav_index"].is_null() {
            native_writer::nav::admit(self, record, 5).map_err(|(_, error)| error)?;
        }
        let pin = self.cargo_build()?;
        record["cargo_slot_wait"] = json!({"started": chrono::Utc::now().to_rfc3339()});
        self.save(record)?;
        let outcome = native_writer::wait::retry(
            self,
            record,
            "cargo",
            native_writer::wait::check_capacity,
            |host| {
                host.cargo_slot(&pin)?;
                let place = host.claim_build_place(&pin)?;
                host.cargo_slot
                    .get()
                    .ok_or("native Cargo target was released")?
                    .place
                    .replace(Some(place));
                Ok(())
            },
        );
        record["cargo_slot_wait"]["ended"] = json!(chrono::Utc::now().to_rfc3339());
        self.save(record)?;
        outcome
    }
    /// Run one writer turn with its Git configuration pinned.
    fn execute(&mut self, session_id: Option<&str>, prompt: &str) -> Result<String, String> {
        let _place = self.cargo_slot.get().and_then(|slot| slot.place.take());
        crate::gitconfig_guard::turn::guard(&self.cwd, || {
            #[cfg(test)]
            if let Some(argv) = test_seam::turn() {
                return test_seam::run_turn_stand_in(self, &argv, session_id);
            }
            session::execute(self, session_id, prompt)
        })
    }
    fn memory_brief(&self) -> Option<String> {
        if !crate::memory_legs::configured() {
            return None;
        }
        Some(crate::memory_legs::block(
            &self.memory_scope()?,
            &self.memory_handoff()?,
            &crate::memory_legs::Cli,
        ))
    }
    fn memory_reminder(&self) -> Option<String> {
        if !crate::memory_legs::configured() {
            return None;
        }
        self.memory_scope()?;
        Some(format!(
            "Append public memory envelopes for this run only to `{}`.\n\n",
            self.memory_handoff()?.display()
        ))
    }
    fn submit_memory(&self) -> Option<Value> {
        if !crate::memory_legs::configured() {
            return None;
        }
        crate::memory_legs::native_submission(
            &self.memory_scope()?,
            &self.memory_handoff()?,
            &crate::memory_legs::Cli,
        )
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
    /// Preserve the final edits in the private run directory.
    fn capture_uncommitted(&self, head: &str) -> Result<Value, String> {
        recovery::capture(&self.cwd, &self.tool_path, &self.record_path, head)
    }
    /// Pin the commit even if the intake command is unavailable.
    fn collect_alpha(&mut self, head: &str) -> Result<Option<Value>, String> {
        let row = output(&mut review_route::alpha_command(self, head)?)?;
        serde_json::from_str(&row)
            .map(Some)
            .map_err(|error| error.to_string())
    }
    /// Detach intake so its Git and check operations run after writer-place release.
    fn defer_alpha(&mut self, head: &str) -> Result<Option<Value>, String> {
        review_route::detach_alpha(self, head).map(Some)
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

    fn replace_fast_check_host(&mut self, record: &Value, busy_host: &str) -> Option<Value> {
        self.choose_check_host(record["host"].as_str()?, Some(busy_host))
            .ok()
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
        self.stamp(head)
            .is_ok_and(|stamp| stamp_is_green(&stamp, head))
    }
    fn review(&mut self, head: &str, previous: Option<&Value>) -> Result<Value, String> {
        #[cfg(test)]
        {
            if let Some(argv) = test_seam::review() {
                return test_seam::run_review_stand_in(self, &argv, head);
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
        self.push_owned(head, PublicationPurpose::Accepted)
    }
    fn push_at_quota(&mut self, head: &str) -> Result<Option<String>, String> {
        self.push_owned(head, PublicationPurpose::QuotaStop)
    }
    /// Only managed lanes can receive a head awaiting review.
    fn push_for_review(&mut self, head: &str) -> Result<Option<String>, String> {
        if !self.lab.enabled
            && self
                .push_ref
                .as_deref()
                .is_some_and(pg_worker_core::fast_check_stamp::is_lane_target)
        {
            self.push(head)
        } else {
            Ok(None)
        }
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
        self.save_with_observer(record, |host, ended| {
            if !host.cwd.join(".git").is_file() {
                return Ok(());
            }
            use pg_worker_core::work_copies::{observe, CopyState};
            let state = if ended {
                CopyState::Ended
            } else {
                CopyState::Live
            };
            observe(&host.cwd, state).map_err(|error| error.to_string())
        })
    }
}
