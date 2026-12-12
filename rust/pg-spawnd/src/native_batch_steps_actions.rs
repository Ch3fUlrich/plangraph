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
        mut record: Value,
        services: Services,
        args: &Args,
        branch: String,
    ) -> Self {
        // A restart reports its own terminal row: advance the resume number exactly as
        // `native_writer_commands::reopen` does, so the writer ledger accepts the new row.
        if record["batch_steps_file"].is_string() {
            let next = record["resume_number"]
                .as_u64()
                .unwrap_or(0)
                .saturating_add(1);
            record["resume_number"] = json!(next);
        }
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

    /// One review run. `base_stale` means `origin/main` (or the review basis) moved after the
    /// saved fast checks; re-run fast checks to publish a new stamp and basis, then retry,
    /// as `native_writer::writer_attempt`'s base retry does. The first run plus these retries
    /// stay within `REVIEW_TRIES` reviews in total, and every stale report is saved as
    /// `review_base_retry`.
    fn review_run(&mut self, head: &str, stamp: &str) -> Result<Value, String> {
        let mut run = self.host.review(head, self.previous_review.as_ref())?;
        for _ in 1..native_writer::REVIEW_TRIES {
            if run["status"] != "base_stale" {
                return Ok(run);
            }
            self.record["review_base_retry"] = run.clone();
            let refreshed = self.fast_checks(head)?.stamp;
            if refreshed != stamp {
                return Err("base_stale retry moved the fast-check stamp".into());
            }
            self.stamp(head, Some(stamp))?;
            run = self.host.review(head, self.previous_review.as_ref())?;
        }
        if run["status"] == "base_stale" {
            self.record["review_base_retry"] = run.clone();
            return Err(run["reason"]
                .as_str()
                .unwrap_or("base_stale: native review basis changed after fast checks")
                .to_owned());
        }
        Ok(run)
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
        if let Ok(head) = self.host.head() {
            self.record["final_head"] = json!(head);
            native_writer::collect_terminal_head(&mut self.host, &mut self.record, &head);
        }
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
        native_writer::check_disk_floor(self.host.disk_gb()?)?;
        let _guard = crate::writer_control::mutation_guard(&self.host.record_path)?;
        self.host.prepare_at(Some(base))?;
        // Worktree creation can consume disk after admission, exactly as in the native driver.
        native_writer::check_disk_floor(self.host.disk_gb()?)?;
        self.record["base_admitted"] = json!(true);
        self.record["admitted_base_sha"] = json!(base);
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
        let run = self.review_run(head, stamp)?;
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
        native_writer::verify_round_head(&mut self.host, &self.record, session, head)
            .map_err(|(_, reason)| reason)?;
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
        native_writer::begin_fix_round(&mut self.record, session, head);
        let (_, fixed) = self.turn(Some(session), &prompt)?;
        native_writer::complete_fix_round(&mut self.record, &fixed);
        self.host.save(&self.record)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_writer_host::{test_seam, Host};
    use pg_spawnd::batch_steps_cli::Args;
    use pg_worker_core::{
        batch_steps::BatchSteps, cargo_build_target::Placement,
        executable_test_support::write_private_executable,
    };
    use serde_json::json;
    use std::{fs, path::Path};

    const ITEMS: [&str; 1] = ["demo:ONE"];
    const SESSION: &str = "writer-session";

    fn git(dir: &Path, args: &[&str]) -> String {
        let mut command = pg_worker_core::git_test_support::command(dir);
        command
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args);
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn node(name: &str) -> Vec<String> {
        vec![
            std::env::current_exe()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            "--exact".into(),
            format!("native_writer_host::batch_steps_actions::tests::{name}"),
            "--nocapture".into(),
        ]
    }

    fn services(root: &Path, run: &Path, tools: &Path, base: &str) -> Services {
        Services {
            repo: "demo/repo".into(),
            batch: "fixture".into(),
            base: base.into(),
            run_id: "run-fixture".into(),
            repo_dir: root.into(),
            tool_path: format!("{}:/usr/bin:/bin", tools.display()),
            claim_path: run.join("batch-steps-claim.json"),
            ci: tools.join("ci"),
            train: tools.join("train"),
            adoption: None,
        }
    }

    fn args(run: &Path, repo: &Path, brief: &Path, provider: &Path, base: &str) -> Args {
        Args {
            repo: repo.into(),
            batch_key: "fixture".into(),
            items: ITEMS.map(str::to_owned).to_vec(),
            base: base.into(),
            brief: brief.into(),
            steps: run.join("steps.json"),
            request: run.join("native-request.json"),
            ci_class_command: provider.into(),
            train_join_command: provider.into(),
        }
    }

    fn request() -> Value {
        json!({"prompt":"fixture prompt\n","card":{}})
    }

    fn host(root: &Path, run: &Path, repo: &Path, tools: &Path) -> Host {
        let record = json!({
            "run_id":"run-fixture","run_kind":"native-codex","host":"fixture","status":"running",
            "repo":repo,"cwd":repo,"review_dir":run.join("reviews"),
            "tool_path":format!("{}:/usr/bin:/bin", tools.display()),
            "base_ref":"refs/heads/main",
            "cargo_build": Placement::legacy(root.join("cargo")),
        });
        let mut host = Host::from_request(&request(), &record, run.join("record.json")).unwrap();
        host.fast_checks_stand_in = crate::native_writer_host::review_tests::stand_in_argv();
        host
    }

    fn ledger_host(root: &Path, run: &Path) -> Host {
        Host {
            cargo_slot: Default::default(),
            fixture_build: Default::default(),
            lab: Default::default(),
            repo: root.into(),
            run_id: "run-fixture".into(),
            cwd: root.into(),
            reviews: run.join("reviews"),
            record_path: run.join("record.json"),
            base_ref: "refs/heads/main".into(),
            tool_path: std::env::var("PATH").unwrap(),
            effort: crate::native_writer_host::WRITER_EFFORT.into(),
            state: root.into(),
            brief: "brief".into(),
            push_ref: None,
            fast_checks_stand_in: None,
            reviews_started: 0,
            review_override: None,
            review_cli: vec!["false".into()],
            python_src: None,
        }
    }

    /// What a test host runs in place of a Codex turn: this executable commits one fixture
    /// change and prints the bound session id.
    #[test]
    fn turn_stand_in() {
        if std::env::var_os("PLANGRAPH_STAND_IN_SESSION").is_none() {
            return;
        }
        let dir = std::env::current_dir().unwrap();
        let counter = dir.parent().unwrap().join("turn-count");
        let turn = fs::read_to_string(&counter)
            .ok()
            .and_then(|text| text.trim().parse::<u32>().ok())
            .unwrap_or(0)
            + 1;
        fs::write(&counter, turn.to_string()).unwrap();
        fs::write(dir.join("fixture.txt"), format!("turn {turn}\n")).unwrap();
        let mut command = pg_worker_core::git_test_support::command(&dir);
        command.args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "add",
            "fixture.txt",
        ]);
        assert!(command.output().unwrap().status.success());
        git(&dir, &["commit", "-qm", "writer turn"]);
        println!("SESSION: {}", SESSION);
    }

    /// What a test host runs in place of the review seat: a stale basis once, then a finding,
    /// then an acceptance, all for the requested head.
    #[test]
    fn review_stand_in() {
        if std::env::var_os("PLANGRAPH_STAND_IN_REVIEW_HEAD").is_none() {
            return;
        }
        let head = std::env::var("PLANGRAPH_STAND_IN_REVIEW_HEAD").unwrap();
        let dir = std::env::current_dir().unwrap();
        let counter = dir.parent().unwrap().join("review-count");
        let round = fs::read_to_string(&counter)
            .ok()
            .and_then(|text| text.trim().parse::<u32>().ok())
            .unwrap_or(0)
            + 1;
        fs::write(&counter, round.to_string()).unwrap();
        let answer = match round {
            1 => json!({"status":"base_stale","head":head,
                "reason":"base_stale: native review basis changed after fast checks"}),
            2 => json!({"run_id":"run-review1","head":head,"verdict":"REQUEST_CHANGES",
                "text":"HIGH fixture.txt:1 - fixture finding\n"}),
            _ => json!({"run_id":"run-review2","head":head,"verdict":"ACCEPT",
                "text":"FIXED fixture.txt:1 - fixture finding\n"}),
        };
        println!("{answer}");
    }

    /// What a test host runs in place of a review seat that never finds a stable basis.
    #[test]
    fn stale_review_stand_in() {
        if std::env::var_os("PLANGRAPH_STAND_IN_REVIEW_HEAD").is_none() {
            return;
        }
        let head = std::env::var("PLANGRAPH_STAND_IN_REVIEW_HEAD").unwrap();
        let dir = std::env::current_dir().unwrap();
        let counter = dir.parent().unwrap().join("stale-count");
        let round = fs::read_to_string(&counter)
            .ok()
            .and_then(|text| text.trim().parse::<u32>().ok())
            .unwrap_or(0)
            + 1;
        fs::write(&counter, round.to_string()).unwrap();
        println!(
            "{}",
            json!({"status":"base_stale","head":head,
                "reason":"base_stale: native review basis changed after fast checks"})
        );
    }

    /// What a test host runs in place of a review seat that accepts the requested head.
    #[test]
    fn accept_review_stand_in() {
        if std::env::var_os("PLANGRAPH_STAND_IN_REVIEW_HEAD").is_none() {
            return;
        }
        let head = std::env::var("PLANGRAPH_STAND_IN_REVIEW_HEAD").unwrap();
        println!(
            "{}",
            json!({"run_id":"run-accept1","head":head,"verdict":"ACCEPT",
                "text":"FIXED fixture.txt:1 - fixture finding\n"})
        );
    }

    fn fixture() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let run = root.path().join("runs/run-fixture");
        fs::create_dir_all(&run).unwrap();
        let repo = root.path().join("repo");
        fs::create_dir(&repo).unwrap();
        let remote = root.path().join("origin.git");
        git(
            root.path(),
            &["init", "-q", "--bare", remote.to_str().unwrap()],
        );
        git(&repo, &["init", "-q", "-b", "main"]);
        git(
            &repo,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        fs::write(repo.join("fixture.txt"), "base\n").unwrap();
        git(&repo, &["add", "fixture.txt"]);
        git(&repo, &["commit", "-qm", "base"]);
        let base = git(&repo, &["rev-parse", "HEAD"]);
        git(&repo, &["push", "-q", "origin", "main"]);
        git(
            &repo,
            &[
                "update-ref",
                "refs/plangraph/native/run-fixture/base",
                &base,
            ],
        );
        let tools = root.path().join("tools");
        fs::create_dir(&tools).unwrap();
        write_private_executable(
            tools.join("pg"),
            "#!/bin/sh\ncase \"$1\" in\nclaim-batch|heartbeat-batch)\n  printf '%s\\n' '{\"results\":[{\"key\":\"demo:ONE\",\"epoch\":7,\"lease_until\":\"2099-01-01T00:00:00Z\"}]}'\n  ;;\n*) exit 99;;\nesac\n",
        );
        (root, run, tools)
    }

    /// A fake `df` that reports `first_gb` on its first call and `second_gb` afterwards.
    fn write_df(tools: &Path, counter: &Path, first_gb: u64, second_gb: u64) {
        write_private_executable(
            tools.join("df"),
            format!(
                "#!/bin/sh\ncount=0\nif [ -f '{}' ]; then count=$(cat '{}'); fi\ncount=$((count+1))\nprintf '%s\\n' \"$count\" > '{}'\nif [ \"$count\" -gt 1 ]; then avail={}; else avail={}; fi\nprintf 'Filesystem 1024-blocks Used Available Capacity Mounted on\\n'\nprintf 'fixture 1000 0 %s 0%% /\\n' \"$avail\"\n",
                counter.display(),
                counter.display(),
                counter.display(),
                second_gb * 1024 * 1024,
                first_gb * 1024 * 1024,
            ),
        );
    }

    #[test]
    fn worktree_start_checks_the_disk_floor_before_and_after_prepare() {
        // The pre-check refuses before a worktree exists; the post-check catches the disk a
        // worktree creation consumed. Reverting either check leaves one row below green.
        for (first_gb, second_gb, created) in [(4, 10, false), (10, 4, true)] {
            let (root, run, tools) = fixture();
            let repo = root.path().join("repo");
            let worktree = root.path().join("worktree");
            let brief = root.path().join("brief.md");
            fs::write(&brief, "fixture prompt\n").unwrap();
            let provider = tools.join("provider");
            write_private_executable(&provider, "#!/bin/sh\nexit 0\n");
            let base = git(&repo, &["rev-parse", "HEAD"]);
            fs::create_dir_all(run.join("cargo")).unwrap();
            write_df(&tools, &root.path().join("df-count"), first_gb, second_gb);
            let record = json!({
                "run_id":"run-fixture","run_kind":"native-codex","host":"fixture","status":"running",
                "repo":repo,"cwd":worktree,"review_dir":run.join("reviews"),
                "tool_path":format!("{}:/usr/bin:/bin", tools.display()),
                "base_ref":"refs/heads/main",
                "cargo_build": Placement::legacy(run.join("cargo")),
            });
            fs::write(run.join("record.json"), record.to_string()).unwrap();
            let args = args(&run, &repo, &brief, &provider, &base);
            let items: Vec<String> = ITEMS.map(str::to_owned).into();
            let mut actions = Actions::new(
                Host::from_request(&request(), &record, run.join("record.json")).unwrap(),
                record.clone(),
                services(root.path(), &run, &tools, &base),
                &args,
                "lane/fixture".into(),
            );
            let claim = actions.claim(&items).unwrap();
            let error = actions.worktree(&claim.claim, &base).unwrap_err();
            assert!(error.contains("need 5 GB"), "{error}");
            assert_eq!(worktree.exists(), created);
        }
    }

    #[test]
    fn review_base_stale_retries_stop_at_the_native_review_try_budget() {
        let (root, run, tools) = fixture();
        let repo = root.path().join("repo");
        let brief = root.path().join("brief.md");
        fs::write(&brief, "fixture prompt\n").unwrap();
        let provider = tools.join("provider");
        write_private_executable(&provider, "#!/bin/sh\nexit 0\n");
        let head = git(&repo, &["rev-parse", "HEAD"]);
        fs::create_dir_all(run.join("cargo")).unwrap();
        let record = json!({
            "run_id":"run-fixture","run_kind":"native-codex","host":"fixture","status":"running",
            "repo":repo,"cwd":repo,"review_dir":run.join("reviews"),
            "tool_path":format!("{}:/usr/bin:/bin", tools.display()),
            "base_ref":"refs/heads/main",
            "cargo_build": Placement::legacy(run.join("cargo")),
        });
        fs::write(run.join("record.json"), record.to_string()).unwrap();
        let args = args(&run, &repo, &brief, &provider, &head);
        let items: Vec<String> = ITEMS.map(str::to_owned).into();
        test_seam::install(None, Some(node("stale_review_stand_in")));
        let mut actions = Actions::new(
            host(root.path(), &run, &repo, &tools),
            record.clone(),
            services(root.path(), &run, &tools, &head),
            &args,
            "lane/fixture".into(),
        );
        actions.claim(&items).unwrap();
        let checks = actions.fast_checks(&head).unwrap();
        let error = actions.review(&head, &checks.stamp).unwrap_err();
        assert!(error.contains("base_stale"), "{error}");
        assert_eq!(
            fs::read_to_string(root.path().join("stale-count")).unwrap(),
            "3"
        );
        assert_eq!(actions.record["review_base_retry"]["status"], "base_stale");
        test_seam::install(None, None);
    }

    #[test]
    fn accepted_review_reaches_the_lane_push() {
        let (root, run, tools) = fixture();
        let repo = root.path().join("repo");
        let brief = root.path().join("brief.md");
        fs::write(&brief, "fixture prompt\n").unwrap();
        let provider = tools.join("provider");
        write_private_executable(&provider, "#!/bin/sh\nexit 0\n");
        write_private_executable(tools.join("gh"), "#!/bin/sh\nprintf '7\\n'\n");
        let head = git(&repo, &["rev-parse", "HEAD"]);
        fs::create_dir_all(run.join("cargo")).unwrap();
        let record = json!({
            "run_id":"run-fixture","run_kind":"native-codex","host":"fixture","status":"running",
            "repo":repo,"cwd":repo,"review_dir":run.join("reviews"),
            "tool_path":format!("{}:/usr/bin:/bin", tools.display()),
            "base_ref":"refs/heads/main",
            "cargo_build": Placement::legacy(run.join("cargo")),
        });
        fs::write(run.join("record.json"), record.to_string()).unwrap();
        let args = args(&run, &repo, &brief, &provider, &head);
        let items: Vec<String> = ITEMS.map(str::to_owned).into();
        test_seam::install(None, Some(node("accept_review_stand_in")));
        let mut actions = Actions::new(
            host(root.path(), &run, &repo, &tools),
            record.clone(),
            services(root.path(), &run, &tools, &head),
            &args,
            "lane/fixture".into(),
        );
        actions.claim(&items).unwrap();
        let checks = actions.fast_checks(&head).unwrap();
        let accepted = actions.review(&head, &checks.stamp).unwrap();
        assert!(matches!(accepted.verdict, Verdict::Accept));
        let pushed = actions
            .push(&head, &checks.stamp, &accepted.review)
            .unwrap();
        assert_eq!(pushed.pr, 7);
        assert_eq!(
            git(
                &root.path().join("origin.git"),
                &["rev-parse", "refs/heads/lane/fixture"]
            ),
            head
        );
        assert_eq!(actions.record["review"]["verdict"], "ACCEPT");
        assert_eq!(
            actions.record["reviews"][0]["head_acceptance"]["head"],
            head
        );
        test_seam::install(None, None);
    }

    #[test]
    fn failed_batch_finish_then_restart_appends_the_next_resume_number() {
        let (root, run, _) = fixture();
        let base = "1".repeat(40);
        let args = args(
            &run,
            &root.path().join("repo"),
            &root.path().join("brief.md"),
            &root.path().join("provider"),
            &base,
        );
        fs::create_dir_all(run.join("reviews")).unwrap();
        let record = json!({
            "run_id":"run-fixture","run_kind":"native-codex","host":"fixture",
            "status":"running","started":0,"repo":root.path(),"cwd":root.path(),
            "review_dir":run.join("reviews"),"tool_path":"/usr/bin:/bin",
            "base_ref":"refs/heads/main"
        });
        let mut first = Actions::new(
            ledger_host(root.path(), &run),
            record,
            services(root.path(), &run, &root.path().join("tools"), &base),
            &args,
            "lane/fixture".into(),
        );
        first.finish(4).unwrap();

        let mut saved: Value =
            serde_json::from_slice(&fs::read(run.join("record.json")).unwrap()).unwrap();
        saved["batch_steps_file"] = json!(args.steps.clone());
        let mut second = Actions::new(
            ledger_host(root.path(), &run),
            saved,
            services(root.path(), &run, &root.path().join("tools"), &base),
            &args,
            "lane/fixture".into(),
        );
        second.finish(0).unwrap();

        let rows: Vec<Value> = fs::read_to_string(run.join("ledger.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["resume_number"], Value::Null);
        assert_eq!(rows[1]["resume_number"], json!(1));
        assert_eq!(rows[1]["exit_code"], json!(0));
    }

    #[test]
    fn native_write_review_fix_accept_replays_on_the_same_session_after_restart() {
        let (root, run, tools) = fixture();
        let repo = root.path().join("repo");
        let repo_text = repo.to_str().unwrap().to_owned();
        let brief = root.path().join("brief.md");
        fs::write(&brief, "fixture prompt\n").unwrap();
        let provider = tools.join("provider");
        write_private_executable(&provider, "#!/bin/sh\nexit 0\n");
        let base = git(&repo, &["rev-parse", "HEAD"]);
        fs::create_dir_all(run.join("cargo")).unwrap();
        let record = json!({
            "run_id":"run-fixture","run_kind":"native-codex","host":"fixture","status":"running",
            "repo":repo,"cwd":repo,"review_dir":run.join("reviews"),
            "tool_path":format!("{}:/usr/bin:/bin", tools.display()),
            "base_ref":"refs/heads/main",
            "cargo_build": Placement::legacy(run.join("cargo")),
        });
        fs::write(run.join("record.json"), record.to_string()).unwrap();
        let args = args(&run, &repo, &brief, &provider, &base);
        let items: Vec<String> = ITEMS.map(str::to_owned).into();
        test_seam::install(Some(node("turn_stand_in")), Some(node("review_stand_in")));

        let mut actions = Actions::new(
            host(root.path(), &run, &repo, &tools),
            record.clone(),
            services(root.path(), &run, &tools, &base),
            &args,
            "lane/fixture".into(),
        );
        let claim = actions.claim(&items).unwrap();
        let written = actions.write(&repo_text, &brief.to_string_lossy()).unwrap();
        let (head1, session) = (written.head, written.session);
        assert_eq!(session, SESSION);
        let checks = actions.fast_checks(&head1).unwrap();
        let review = actions.review(&head1, &checks.stamp).unwrap();
        assert!(matches!(review.verdict, Verdict::RequestChanges));
        // The first review reported a changed basis; the retry re-ran fast checks and reviewed again.
        assert_eq!(
            fs::read_to_string(root.path().join("review-count")).unwrap(),
            "2"
        );
        assert_eq!(actions.record["review_base_retry"]["status"], "base_stale");
        let fixed = actions.fix(&head1, &session, &review.review).unwrap();
        let head2 = fixed.head;
        assert_ne!(head2, head1);

        let saved: BatchSteps = serde_json::from_value(json!({
            "version":1,"repo":"demo/repo","batch_key":"fixture",
            "rows":[
                {"step":{"type":"claim","items":items.clone(),"result":{"status":"completed","output":{"claim":claim.claim.clone()}}},
                 "stage":{"step_index":0,"attempt":1,"started_at_ms":0,"ended_at_ms":0}},
                {"step":{"type":"worktree","claim":claim.claim.clone(),"base":args.base.clone(),
                    "result":{"status":"completed","output":{"worktree":repo_text.clone()}}},
                 "stage":{"step_index":1,"attempt":1,"started_at_ms":1,"ended_at_ms":1}},
                {"step":{"type":"write","worktree":repo_text.clone(),"brief":brief.to_string_lossy(),
                    "result":{"status":"completed","output":{"head":head1.clone(),"session":session.clone()}}},
                 "stage":{"step_index":2,"attempt":1,"started_at_ms":2,"ended_at_ms":2}},
                {"step":{"type":"fast_checks","head":head1.clone(),
                    "result":{"status":"completed","output":{"stamp":checks.stamp.clone()}}},
                 "stage":{"step_index":3,"attempt":1,"started_at_ms":3,"ended_at_ms":3}},
                {"step":{"type":"review","head":head1.clone(),"stamp":checks.stamp.clone(),
                    "result":{"status":"completed","output":{"verdict":"request_changes","review":review.review.clone()}}},
                 "stage":{"step_index":4,"attempt":1,"started_at_ms":4,"ended_at_ms":4}},
                {"step":{"type":"fix","head":head1,"session":session.clone(),"review":review.review.clone(),
                    "result":{"status":"completed","output":{"head":head2.clone()}}},
                 "stage":{"step_index":5,"attempt":1,"started_at_ms":5,"ended_at_ms":5}},
            ]
        }))
        .unwrap();
        saved.validate().unwrap();

        let restarted: Value =
            serde_json::from_slice(&fs::read(run.join("record.json")).unwrap()).unwrap();
        let mut resumed = Actions::new(
            host(root.path(), &run, &repo, &tools),
            restarted,
            services(root.path(), &run, &tools, &base),
            &args,
            "lane/fixture".into(),
        );
        resumed.restore(&saved).unwrap();
        assert_eq!(resumed.record["session_id"], SESSION);
        let checks = resumed.fast_checks(&head2).unwrap();
        let accepted = resumed.review(&head2, &checks.stamp).unwrap();
        assert!(matches!(accepted.verdict, Verdict::Accept));
        assert_eq!(accepted.review, "run-review2");
        assert_eq!(resumed.record["session_id"], SESSION);
        test_seam::install(None, None);
    }
}
