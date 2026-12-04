//! Adapt the native writer and review seat to the saved batch runner.
#[path = "native_batch_steps_replay.rs"]
mod replay;

use super::{
    batch_services::Services,
    commands,
    native_writer::{self, Driver},
    Host,
};
use pg_spawnd::{
    batch_steps_cli::Args,
    step_runner::StepActions,
    step_runner_shell::{CommandRunner, ShellConfig, ShellSteps},
};
use pg_worker_core::{
    batch_steps::{
        BatchSteps, CiClass, Claim, FastChecks, Fix, Push, Review, TrainJoin, Verdict, Worktree,
        Write,
    },
    run::record::valid_run_id,
};
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

struct AdmittedTools(String);

impl CommandRunner for AdmittedTools {
    fn run(&mut self, dir: &Path, argv: &[String]) -> Result<String, String> {
        let (program, args) = argv.split_first().ok_or("empty batch command")?;
        let mut cmd = Command::new(program);
        cmd.current_dir(dir)
            .args(args)
            .env("PATH", &self.0)
            .env_remove("GH_REPO");
        let (code, stdout, stderr) = crate::adapter::run_command(cmd, Duration::from_secs(120))
            .map_err(|error| error.into_error_data().message.into_owned())?;
        if code != 0 {
            return Err(format!("{program} exited {code}: {stderr}"));
        }
        String::from_utf8(stdout).map_err(|error| error.to_string())
    }
}

pub(super) struct Actions {
    host: Host,
    record: Value,
    services: Services,
    shell: ShellSteps<AdmittedTools>,
    steps: PathBuf,
    items: Vec<String>,
    claim: Option<Claim>,
    previous_review: Option<Value>,
    counts: Vec<u64>,
    green: Option<(String, u64, CiClass)>,
    terminal_replay: bool,
}

impl Actions {
    pub(super) fn new(
        host: Host,
        record: Value,
        services: Services,
        args: &Args,
        branch: String,
    ) -> Self {
        let shell = ShellSteps {
            config: ShellConfig {
                repo_dir: host.repo.clone(),
                worktree_dir: host.cwd.clone(),
                branch,
                checks: Vec::new(),
                pr_title: args.batch_key.clone(),
                pr_body: format!("Items: {}", args.items.join(", ")),
            },
            runner: AdmittedTools(host.tool_path.clone()),
        };
        Self {
            host,
            record,
            services,
            shell,
            steps: args.steps.clone(),
            items: args.items.clone(),
            claim: None,
            previous_review: None,
            counts: Vec::new(),
            green: None,
            terminal_replay: false,
        }
    }

    fn renew(&self) -> Result<(), String> {
        self.services.renew(
            &self.items,
            self.claim.as_ref().ok_or("batch claim unavailable")?,
        )
    }

    fn clean_head(&mut self, expected: Option<&str>) -> Result<String, String> {
        let head = self.host.head()?;
        if expected.is_some_and(|expected| expected != head)
            || !self
                .host
                .git(&["status", "--porcelain", "--untracked-files=all"])?
                .is_empty()
        {
            return Err("native worktree differs from the clean batch head".into());
        }
        Ok(head)
    }

    fn stamp(&mut self, head: &str, claimed: Option<&str>) -> Result<String, String> {
        let path = pg_worker_core::worktree::fast_check_stamp(&self.host.cwd, head)
            .map_err(|error| error.to_string())?;
        let green = std::fs::read_to_string(&path)
            .is_ok_and(|text| pg_worker_core::fast_check_stamp::text_is_green(&text, head));
        if claimed.is_some_and(|value| Path::new(value) != path)
            || !green
            || !self.host.stamped(head)
        {
            return Err("batch head has no matching green fast-check stamp".into());
        }
        path.into_os_string()
            .into_string()
            .map_err(|_| "fast-check stamp path is not UTF-8".into())
    }

    fn turn(&mut self, session: Option<&str>, prompt: &str) -> Result<(String, String), String> {
        let actual = native_writer::batch_turn(&mut self.host, &mut self.record, session, prompt)
            .map_err(|(_, reason)| reason)?;
        let head = self.clean_head(None)?;
        if actual.is_empty()
            || session.is_some_and(|expected| actual != expected)
            || !self.host.has_commits_beyond(&self.services.base, &head)?
        {
            return Err(
                "native turn failed to return the bound session and a committed head".into(),
            );
        }
        self.record["session_id"] = json!(actual);
        self.record["final_head"] = json!(head);
        self.host.save(&self.record)?;
        Ok((actual, head))
    }

    fn load_review(&self, head: &str, id: &str, verdict: Verdict) -> Result<Value, String> {
        let receipt = &self.record["batch_review_receipts"][id];
        let expected = match verdict {
            Verdict::Accept => "ACCEPT",
            Verdict::RequestChanges => "REQUEST_CHANGES",
        };
        if receipt["run_id"] != id || receipt["head"] != head || receipt["verdict"] != expected {
            return Err("native review receipt differs from the batch checkpoint".into());
        }
        Ok(receipt.clone())
    }

    fn save_review(&mut self, run: Value, verdict: Verdict) {
        if matches!(verdict, Verdict::RequestChanges) {
            self.counts
                .push(native_writer::high_med(run["text"].as_str().unwrap_or("")));
            self.previous_review = Some(run.clone());
        } else {
            self.previous_review = None;
        }
        native_writer::record_review(&mut self.record, run);
    }

    fn activate(&mut self) -> Result<(), String> {
        native_writer::clear_ended(&mut self.record, native_writer::SAVED_REOPEN_FIELDS);
        commands::mark_process(&mut self.record);
        self.record["batch_steps_file"] = json!(self.steps);
        self.record["base_sha"] = json!(self.services.base);
        self.record["admitted_base_sha"] = self.record["base_sha"].clone();
        self.record["status"] = json!("running");
        self.record["effort"] = json!(self.host.effort);
        self.record["requested_model"] = json!(super::WRITER_MODEL);
        self.record["manifest"] = json!({"name":self.host.run_id, "host":self.record["host"],
            "worktree":self.host.cwd, "brief":self.host.brief, "effort":self.host.effort, "try_count":1});
        self.host.save(&self.record)
    }
}

impl StepActions for Actions {
    fn restore(&mut self, steps: &BatchSteps) -> Result<(), String> {
        self.restore_checkpoint(steps)
    }

    fn finish(&mut self, code: i32) -> Result<(), String> {
        if self.terminal_replay && self.record["exit_code"] == code {
            return Ok(());
        }
        self.record["exit_code"] = json!(code);
        self.record["status"] = json!(if code == 0 { "completed" } else { "failed" });
        self.record["ended"] = json!(pg_worker_core::run::finalize::now());
        self.host.save(&self.record)
    }

    fn claim(&mut self, items: &[String]) -> Result<Claim, String> {
        let claim = self.services.claim(items)?;
        self.claim = Some(Claim {
            claim: claim.claim.clone(),
        });
        Ok(claim)
    }

    fn worktree(&mut self, claim: &str, base: &str) -> Result<Worktree, String> {
        if self.claim.as_ref().is_none_or(|saved| saved.claim != claim) {
            return Err("worktree step requested another batch claim".into());
        }
        self.renew()?;
        if self.host.disk_gb()? < 2 {
            return Err("disk below native writer floor".into());
        }
        let _guard = crate::writer_control::mutation_guard(&self.host.record_path)?;
        self.host.prepare_at(Some(base))?;
        self.record["base_admitted"] = json!(true);
        self.host.save(&self.record)?;
        Ok(Worktree {
            worktree: self
                .host
                .cwd
                .to_str()
                .ok_or("worktree path is not UTF-8")?
                .into(),
        })
    }

    fn write(&mut self, worktree: &str, _: &str) -> Result<Write, String> {
        self.renew()?;
        let base = self.services.base.clone();
        if Path::new(worktree) != self.host.cwd {
            return Err("write requested another worktree".into());
        }
        self.clean_head(Some(&base))?;
        let brief = self.host.brief.clone();
        let skill = self.host.skill(crate::role_header::skill_name(&brief)).ok();
        let prompt = crate::role_header::compose("codex", &brief, skill.as_deref());
        let (session, head) = self.turn(None, &prompt)?;
        Ok(Write { head, session })
    }

    fn fast_checks(&mut self, head: &str) -> Result<FastChecks, String> {
        self.renew()?;
        self.clean_head(Some(head))?;
        let basis = self
            .host
            .prepare_review(head)?
            .ok_or("native review basis unavailable")?;
        if basis.base != self.services.base
            || basis.head != head
            || basis.already_on_main
            || basis.mode == "conflict"
        {
            return Err("native review basis differs from the active batch".into());
        }
        self.host.fast_checks(head)?;
        let stamp = self.stamp(head, None)?;
        self.record["review_base"] = json!(basis);
        self.record["final_head"] = json!(head);
        self.record["fast_checks"] = json!({"head":head,"status":"passed","review_base":basis});
        self.host.save(&self.record)?;
        Ok(FastChecks { stamp })
    }

    fn review(&mut self, head: &str, stamp: &str) -> Result<Review, String> {
        self.renew()?;
        self.clean_head(Some(head))?;
        self.stamp(head, Some(stamp))?;
        let run = self.host.review(head, self.previous_review.as_ref())?;
        let id = run["run_id"]
            .as_str()
            .filter(|id| valid_run_id(id))
            .ok_or("native review did not return a run receipt")?
            .to_owned();
        if run["head"] != head {
            return Err("native review returned another head".into());
        }
        let verdict = match run["verdict"].as_str() {
            Some("ACCEPT") => Verdict::Accept,
            Some("REQUEST_CHANGES")
                if run["text"]
                    .as_str()
                    .is_some_and(|text| !text.trim().is_empty()) =>
            {
                Verdict::RequestChanges
            }
            _ => return Err("native reviewer did not provide an exact, actionable verdict".into()),
        };
        self.record["batch_review_receipts"][&id] = run.clone();
        self.save_review(run, verdict);
        self.host.save(&self.record)?;
        Ok(Review {
            verdict,
            review: id,
        })
    }

    fn fix(&mut self, head: &str, session: &str, review: &str) -> Result<Fix, String> {
        self.renew()?;
        self.clean_head(Some(head))?;
        if self.record["session_id"] != session {
            return Err("fix requested another writer session".into());
        }
        if let Some(reason) = native_writer::round_stop(&self.counts) {
            return Err(format!("round_stop: {reason}"));
        }
        let receipt = self.load_review(head, review, Verdict::RequestChanges)?;
        let text = receipt["text"].as_str().ok_or("missing review findings")?;
        let prompt = format!("Open findings for {head}; fix them in this writer session:\n{text}");
        let (_, fixed) = self.turn(Some(session), &prompt)?;
        if fixed == head {
            return Err("fix left the batch head unchanged".into());
        }
        Ok(Fix { head: fixed })
    }

    fn push(&mut self, head: &str, stamp: &str, review: &str) -> Result<Push, String> {
        self.renew()?;
        self.stamp(head, Some(stamp))?;
        let accepted = self.load_review(head, review, Verdict::Accept)?;
        self.host.gates()?;
        let _guard = crate::writer_control::mutation_guard(&self.host.record_path)?;
        self.clean_head(Some(head))?;
        self.record["review"] = accepted;
        if !native_writer::record_head_acceptance(&mut self.record, head) {
            return Err("accepted head has no native review seat evidence".into());
        }
        self.host.save(&self.record)?;
        self.shell.push(head, stamp)
    }

    fn ci_class(&mut self, head: &str, pr: u64) -> Result<CiClass, String> {
        self.renew()?;
        let output = self.services.ci_class(head, pr)?;
        self.green = Some((
            head.into(),
            pr,
            CiClass {
                classification: output.classification,
                run: output.run,
                attempt: output.attempt,
            },
        ));
        Ok(output)
    }

    fn train_join(
        &mut self,
        head: &str,
        pr: u64,
        run: u64,
        attempt: u32,
    ) -> Result<TrainJoin, String> {
        self.renew()?;
        let Some((saved_head, saved_pr, ci)) = &self.green else {
            return Err("recorded CI evidence unavailable".into());
        };
        if (saved_head.as_str(), *saved_pr, ci.run, ci.attempt) != (head, pr, run, attempt) {
            return Err("train join differs from the recorded CI attempt".into());
        }
        self.services.train_join(head, pr, ci)
    }
}
