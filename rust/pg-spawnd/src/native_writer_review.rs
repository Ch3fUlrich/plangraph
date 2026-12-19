//! Native writer reviews, short gates and exact-head evidence.
use super::{context, review_group, Host};
pub(crate) use crate::native_review_verdict::review_verdict;
use crate::{
    late_review,
    native_writer::{self, Driver},
};
use pg_worker_core::review_split::REVIEW_OUTPUT_SECTION;
use pg_worker_core::run::record_io::atomic_write_private;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

pub(super) use pg_spawnd::head_gate::scrub_words;
#[rustfmt::skip]
pub(super) fn native_skips(stdout: &str, stderr: &str) -> String {
    const CODEX: [&str; 3] = [
        "codex_readiness::tests::workspace_write_commit_passes_in_the_real_sandbox_when_it_can_start",
        "native_writer_sandbox::tests::a_write_outside_the_named_roots_is_refused_in_a_fixture_run",
        "native_writer_sandbox::tests::a_writer_worktree_can_commit_with_the_named_git_directories",
    ];
    const WORKER: &str = "sigkill_mid_attempt_and_mid_timer_stays_pinned reason=requires_temporal_deployment_fixture";
    let rows: std::collections::BTreeSet<_> = stdout.lines().chain(stderr.lines()).filter_map(|line| {
        if line.strip_prefix("PG_FAST_CHECK_SKIP ") == Some(WORKER) {
            return Some(format!("skip {WORKER}\n"));
        }
        let node = line.strip_prefix("test ")?.strip_suffix(" ... ignored, live host check requiring a working Codex sandbox")?;
        CODEX.contains(&node).then(|| format!("skip {node} reason=requires_real_codex_sandbox\n"))
    }).collect();
    format!("skips {}\n{}", rows.len(), rows.into_iter().collect::<String>())
}

/// The diff base of a review card: the previous review's head when the head moved on, else
/// the batch base. A re-review of the same head (after a refuted finding) would otherwise
/// ask for the empty delta head..head.
pub(super) fn review_diff_base<'a>(
    base: &'a str,
    head: &str,
    previous: Option<(&'a str, &str)>,
) -> &'a str {
    previous
        .map(|p| p.0)
        .filter(|prev| *prev != head)
        .unwrap_or(base)
}

/// Native review prompts start with tool instructions, then a separately delimited
/// skill, then the versioned brief. The spawner drops the first two blocks for inline seats.
pub(super) const TOOLS_ONLY_OPEN: &str = "[tools-only]";
pub(super) const TOOLS_ONLY_CLOSE: &str = "[/tools-only]";

/// Oldest-first Git records pair the commit body with its Plan-Item trailer values.
fn skipped_items(brief: &str, log: &str) -> Vec<String> {
    let keys = context::item_keys(brief);
    let mut skipped = BTreeMap::new();
    let mut records = log.split_terminator('\0');
    while let (Some(body), Some(trailers)) = (records.next(), records.next()) {
        for line in body.lines() {
            let Some((key, reason)) = line
                .strip_prefix("SKIPPED ")
                .and_then(|s| s.split_once(' '))
            else {
                continue;
            };
            let reason = reason.trim();
            if keys.binary_search_by(|item| item.as_str().cmp(key)).is_ok()
                && !reason.is_empty()
                && !reason.chars().any(char::is_control)
            {
                skipped.insert(key, format!("SKIPPED {key} {reason}"));
            }
        }
        for key in trailers.lines() {
            skipped.remove(key.trim());
        }
    }
    skipped.into_values().collect()
}

impl Host {
    /// Start a new review budget when activating a saved batch checkpoint.
    pub(super) fn activate_batch(
        &mut self,
        record: &mut Value,
        steps: &Path,
        base: &str,
        deferral: Option<(&str, &pg_worker_core::batch_steps::ReviewRouteCause)>,
    ) -> Result<(), String> {
        native_writer::clear_ended(record, native_writer::SAVED_REOPEN_FIELDS);
        if let Some(fields) = record.as_object_mut() {
            fields.remove("review_deadline_head");
            fields.remove("review_deadline_unix");
        }
        if let Some((head, cause)) = deferral {
            native_writer::review_record::record_deferral(record, head, cause);
        }
        super::commands::mark_process(record);
        record["batch_steps_file"] = json!(steps);
        record["base_sha"] = json!(base);
        record["admitted_base_sha"] = record["base_sha"].clone();
        record["status"] = json!("running");
        record["effort"] = json!(self.effort);
        record["requested_model"] = json!(super::WRITER_MODEL);
        record["manifest"] = native_writer::manifest(record, &self.brief, 1);
        self.save(record)
    }

    pub(super) fn review_delta_base<'a>(
        &self,
        base: &'a str,
        head: &str,
        previous: Option<(&'a str, &str)>,
    ) -> &'a str {
        review_diff_base(
            base,
            head,
            previous.filter(|(prev, _)| {
                self.git(&["merge-base", "--is-ancestor", prev, head])
                    .is_ok()
            }),
        )
    }
    /// Bound the post-check change against the accepted commit and its protected paths.
    pub(super) fn check_fix_within_review(
        &self,
        accepted: &str,
        fixed: &str,
    ) -> Result<bool, String> {
        let oid =
            |value: &str| value.len() == 40 && value.bytes().all(|byte| byte.is_ascii_hexdigit());
        if !oid(accepted) || !oid(fixed) {
            return Ok(false);
        }
        let ancestry = self.git_output(&[
            "--no-replace-objects",
            "merge-base",
            "--is-ancestor",
            accepted,
            fixed,
        ])?;
        match ancestry.status.code() {
            Some(0) => {}
            Some(1) => return Ok(false),
            _ => {
                return Err(format!(
                    "git merge-base: {}",
                    String::from_utf8_lossy(&ancestry.stderr).trim()
                ))
            }
        }
        let source = self.git(&[
            "--no-replace-objects",
            "show",
            &format!("{accepted}:tools/ci_commit_gate.py"),
        ])?;
        let patterns = pg_spawnd::brief_gate_paths::parse(&source)?;
        let mut protected = vec![
            "--no-replace-objects",
            "diff",
            "--name-only",
            "--no-renames",
            accepted,
            fixed,
            "--",
        ];
        protected.extend(patterns.iter().map(String::as_str));
        if !self.git(&protected)?.is_empty() {
            return Ok(false);
        }
        let stats = self.git(&[
            "--no-replace-objects",
            "diff",
            "--numstat",
            "-z",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            accepted,
            fixed,
            "--",
        ])?;
        let lines = stats.split_terminator('\0').try_fold(0usize, |total, row| {
            let mut columns = row.splitn(3, '\t');
            let added = columns.next()?.parse::<usize>().ok()?;
            let removed = columns.next()?.parse::<usize>().ok()?;
            columns.next()?;
            total.checked_add(added)?.checked_add(removed)
        });
        Ok(lines.is_some_and(|total| total <= 50))
    }

    /// Fast-checks stamp of `head`, in the worktree's own git directory.
    pub(super) fn stamp(&self, head: &str) -> Result<PathBuf, String> {
        if head.len() != 40 || !head.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("invalid head".into());
        }
        let gitdir = self.git(&["rev-parse", "--absolute-git-dir"])?;
        Ok(Path::new(&gitdir).join("fast-checks").join(head))
    }
    /// The repository's seconds-fast gates present in the checkout: file size, new-code
    /// language, changelog/docs, commit trailers and, with a words file, the private scrub;
    /// the result is their combined output.
    #[cfg(test)]
    pub(super) fn checks(&self) -> Result<String, String> {
        self.checks_run(None).map(|(log, _)| log)
    }
    pub(super) fn gates_with_scrub(&mut self, scrub: Option<&Path>) -> Result<(), String> {
        let _guard = crate::writer_control::mutation_guard(&self.record_path)?;
        self.git(&["diff", "--exit-code", "HEAD", "--"])?;
        self.checks_run(scrub).map(|_| ())
    }
    /// The gates' output and one receipt check per gate that ran (a failing gate is an error).
    pub(super) fn checks_run(
        &self,
        words: Option<&Path>,
    ) -> Result<(String, Vec<pg_worker_core::fast_check_stamp::Check>), String> {
        let record = super::commands::read_record(&self.record_path).unwrap_or(Value::Null);
        if let Some(failure) = record["gitconfig_gate_failure"].as_str() {
            return Err(failure.into());
        }
        let pin = self.base_pin();
        let head = self.git(&["rev-parse", "HEAD"])?;
        let keys = self.gate_item_keys()?;
        let gate = pg_spawnd::head_gate::Gate {
            cwd: &self.cwd,
            base: &pin,
            head: &head,
            keys: &keys,
            words,
        };
        let admitted_base = self.git(&["rev-parse", "--verify", &pin])?;
        let commit_floor = self
            .clean_ledger_main(&record, &admitted_base, &head)
            .filter(|main| {
                self.git(&["rev-parse", "--verify", &self.review_main_pin()])
                    .as_deref()
                    == Ok(*main)
            });
        pg_spawnd::head_gate::run_with_commit_floor(
            &gate,
            self.push_ref.as_deref(),
            commit_floor,
            |program| self.command(program),
            |command| {
                #[cfg(target_os = "linux")]
                if self.cwd.join("rust/pg-policy/Cargo.toml").is_file() {
                    let build = self.cargo_build()?;
                    if let Some(slot) = self.cargo_slot.get() {
                        super::cargo::configure_build(command, &build, &slot.target.path)?;
                        return Ok(None);
                    }
                    super::cargo::configure_build(command, &build, &build.primary)?;
                    let lease =
                        pg_worker_core::cargo_cache::build_writer_lease(&build, &build.primary)
                            .map_err(|e| format!("check_new_code_lang.py: {e}"))?;
                    return Ok(Some(Box::new(lease)));
                }
                let _ = command;
                Ok(None)
            },
        )
    }

    /// Collect the brief's keys and the typed steering admissions for this run.
    pub(super) fn gate_item_keys(&self) -> Result<Vec<String>, String> {
        let mut assigned = context::item_keys(&self.brief);
        if self.record_path.is_file() {
            let mut writer = crate::records::read_record_file(&self.record_path)
                .map_err(|error| error.into_error_data().message.into_owned())?;
            let directory = self
                .record_path
                .parent()
                .ok_or("writer record directory missing")?;
            crate::native_writer_scope::verify_request(
                &writer,
                &directory.join("native-request.json"),
            )?;
            if writer["lane_admitted"] == true {
                assigned = pg_spawnd::lane_guard::record_keys(&writer)
                    .into_iter()
                    .collect();
            }
            crate::native_steer::project_admissions(directory, &mut writer)?;
            assigned.extend(crate::native_writer_scope::admitted_keys(&writer));
        }
        Ok(assigned)
    }
    /// Item-context evidence of the versioned review brief, from the writer brief and the
    /// exact diff: item keys, whole done criteria, invariants, both SHAs, the public symbols
    /// the diff adds with their first callers, and the exact-head check and session logs.
    fn brief_context(&self, base: &str, head: &str) -> Value {
        let mut context = json!({"base_sha": base, "head_sha": head});
        let keys = self.gate_item_keys().unwrap_or_default();
        if !keys.is_empty() {
            context["item_key"] = json!(keys.join(", "));
        }
        if let Some(done) = context::done_criteria(&self.brief) {
            context["done_criteria"] = json!(done);
        }
        if let Some(invariants) = context::invariants(&self.brief) {
            context["invariants"] = json!(invariants);
        }
        let diff = self.git(&["diff", "-U0", base, head]).unwrap_or_default();
        let symbols = context::changed_symbols(&diff, &|path| {
            self.git(&["show", &format!("{head}:{path}")]).ok()
        });
        if !symbols.is_empty() {
            let names: Vec<&str> = symbols.iter().map(|s| s.name.as_str()).collect();
            context["public_symbols"] = json!(names.join(", "));
            let callers: Vec<String> = symbols
                .iter()
                .filter_map(|symbol| {
                    let grep = self
                        .git(&["grep", "-n", "-w", "--", &symbol.name, "--", "*.rs", "*.py"])
                        .unwrap_or_default();
                    context::callers_line(symbol, &grep)
                })
                .collect();
            if !callers.is_empty() {
                context["callers"] = json!(callers.join("\n"));
            }
        }
        let mut logs = Vec::new();
        if let Ok(stamp) = self.stamp(head) {
            let status = if super::stamp_is_green(&stamp, head) {
                "passed"
            } else {
                "needs-check"
            };
            logs.push(format!("check-role result for {head}: {status}"));
            logs.push(format!(
                "fast checks (exact head): {}",
                stamp.with_extension("log").display()
            ));
            let excerpt = stamp.with_extension("session.log");
            if excerpt.is_file() {
                logs.push(format!(
                    "writer session of the turns that produced this head, with their cargo runs: {}",
                    excerpt.display()
                ));
            }
        }
        if !logs.is_empty() {
            context["test_output_paths"] = json!(logs.join("; "));
        }
        context
    }
    /// Copies the part of the writer session log written since the previous stamped head to
    /// `<stamp>.session.log`: the turns, with their cargo runs, that produced this head. No
    /// session log, no excerpt.
    pub(super) fn session_excerpt(&self, stamp: &Path) -> Result<(), String> {
        let Some(session) = self.record_path.parent().map(|d| d.join("native.log")) else {
            return Ok(());
        };
        let Ok(data) = fs::read(&session) else {
            return Ok(());
        };
        let marker = stamp.with_file_name("session-offset");
        let from: usize = fs::read_to_string(&marker)
            .ok()
            .and_then(|text| text.trim().parse().ok())
            .unwrap_or(0);
        fs::write(
            stamp.with_extension("session.log"),
            &data[from.min(data.len())..],
        )
        .map_err(|e| e.to_string())?;
        fs::write(&marker, data.len().to_string()).map_err(|e| e.to_string())
    }
    /// Render the review range and its recorded evidence with the item context and closing lines.
    pub(super) fn review_prompt(
        &mut self,
        (base, diff_base, rebase): (&str, &str, &Value),
        head: &str,
        previous: Option<(&str, &str)>,
        families: &[String],
        versioned: &str,
        skill: &str,
    ) -> Result<String, String> {
        pg_spawnd::batch_writer_brief::ensure_expanded(versioned)?;
        pg_spawnd::batch_writer_brief::ensure_expanded(&self.brief)?;
        let skill_block = if skill.is_empty() {
            String::new()
        } else {
            format!("[review-skill]\n{skill}\n[/review-skill]\n\n")
        };
        let displayed_base = rebase["mapped_head"].as_str().unwrap_or(diff_base);
        let mut prompt = format!("{TOOLS_ONLY_OPEN}Your working directory is a disposable checkout of the head under review (no push). Open callers, tests and docs to verify each finding; run read-only commands and the tests a finding depends on; never edit. Use the inherited shared CARGO_TARGET_DIR. To read the review diff, run:\ngit diff {displayed_base} {head}\n{TOOLS_ONLY_CLOSE}\n\n{skill_block}{versioned}\n\nWriter brief (item keys and Done-when lines):\n{}\n\nWriter families of {base}..{head} (every one is excluded from this review): {}.\n", self.brief, families.join(", "));
        let (required_tests, keeper) = self.tests_for_head(base, head)?;
        let mut inventory = String::new();
        pg_spawnd::batch_writer_brief::include_required_tests(&mut inventory, &required_tests)?;
        prompt.push_str(&inventory);
        if keeper {
            prompt.push('\n');
            prompt.push_str(&crate::review_test_evidence::keeper_instruction());
            prompt.push('\n');
        }
        let messages = self.git(&[
            "log",
            "--reverse",
            "--topo-order",
            "-z",
            "--format=%B%x00%(trailers:key=Plan-Item,valueonly,unfold)",
            &format!("{base}..{head}"),
        ])?;
        let skipped = skipped_items(&self.brief, &messages);
        if !skipped.is_empty() {
            prompt.push_str("Writer-reported skipped items from the committed range:\n");
            prompt.push_str(&skipped.join("\n"));
            prompt.push_str("\n\n");
        }
        if let Some((previous, _)) = previous.filter(|(previous, _)| {
            *previous != head
                && self.review_delta_base(base, head, Some((previous, ""))) == *previous
        }) {
            let fixes = self.git(&[
                "--no-replace-objects",
                "rev-list",
                "--first-parent",
                "--no-merges",
                "--reverse",
                "--end-of-options",
                &format!("{previous}..{head}"),
            ])?;
            if !fixes.is_empty() {
                prompt.push_str("Writer fix commits in first-parent order\n");
                for commit in fixes.lines() {
                    prompt.push_str(&format!("- {commit}\n"));
                }
                prompt.push_str("\nUse these commits to identify the writer's fixes. The comparison diff also supplies context for those fixes.\n\n");
            }
        }
        match rebase["mode"].as_str() {
            Some("delta") => prompt.push_str(&format!(
                "Git verified that the previous review's head {} maps to {displayed_base} after the rebase. Review {displayed_base}..{head} and inspect the files changed by the base move from {} to {base}. Those paths are {}. Check the interaction with the whole lane and resolve earlier HIGH and MED findings with evidence.\n",
                rebase["previous_head"], rebase["previous_base"], rebase["base_changed_files"],
            )),
            Some("full") => prompt.push_str(&format!(
                "Review the whole change {base}..{head} after the rebase because {}. The previous review judged {}. Check that earlier HIGH and MED findings are fixed or refuted with evidence.\n",
                rebase["reason"].as_str().unwrap_or("the previous head could not be mapped"), rebase["previous_head"],
            )),
            _ => match previous {
                Some((prev, _)) if prev == head => prompt.push_str(&format!("This is a later round on the same head {head}: the previous review (its text follows) judged it and the writer answered its findings with evidence. Review the whole change {base}..{head} and check that every earlier HIGH and MED finding is fixed or refuted with evidence.\n")),
                Some((prev, _)) if prev == diff_base => prompt.push_str(&format!("This is a later round: the previous review judged head {prev} (its text follows). Review the delta {prev}..{head}, check that every earlier HIGH and MED finding is fixed or refuted with evidence, and judge the whole change {base}..{head} where the delta touches it.\n")),
                Some((prev, _)) => prompt.push_str(&format!("The previous review judged head {prev}. Review the whole change {base}..{head} from the recorded destination and check that every earlier HIGH and MED finding is fixed or refuted with evidence.\n")),
                None => prompt.push_str(&format!("The diff is base {base}..head {head}.\n")),
            },
        }
        if let Some((_, text)) = previous {
            prompt.push_str(&format!(
                "----- previous review -----\n{text}\n----- end of previous review -----\n"
            ));
        }
        prompt.push_str(&format!("{REVIEW_OUTPUT_SECTION}Name each finding as file:line and end it with ` - ENTRY POINT path:line` naming the caller or command that triggers the defect. Include one TEST-GAMING: line and a FILES READ: line using the seat's required formats. End with the line HEAD: {head} and then the line VERDICT: ACCEPT or VERDICT: REQUEST_CHANGES.\n"));
        Ok(prompt)
    }
    /// One review run through the spawner, role review with every writer family of the range excluded,
    /// in a disposable worker checkout at `head`; the verdict comes from that run's record.
    pub(super) fn review_run(
        &mut self,
        head: &str,
        previous: Option<&Value>,
    ) -> Result<Value, String> {
        if let Some(reviewed) = previous.and_then(|review| review["head"].as_str()) {
            if !self.has_commits_beyond(reviewed, head)? {
                return Err(format!(
                    "NO-NEW-COMMITS: {head} has no new commits since {reviewed}"
                ));
            }
        }
        let base = self.git(&["rev-parse", &format!("{}^{{commit}}", self.base_pin())])?;
        let base = base.as_str();
        let prev =
            previous.and_then(|review| Some((review["head"].as_str()?, review["text"].as_str()?)));
        let writer = crate::records::read_record_file(&self.record_path).unwrap_or(Value::Null);
        let deadline = writer["review_deadline_unix"].as_f64().unwrap_or_else(|| {
            pg_worker_core::run::finalize::now()
                + f64::from(crate::native_writer::review_budget_seconds())
        });
        let python = self.review_python(&writer)?;
        let readiness = &writer["review_ready"];
        let admitted = if readiness["head"] == head && readiness["status"] == "passed" {
            readiness
        } else {
            &writer["fast_checks"]
        };
        let checked = &admitted["review_base"];
        let (diff_base, pending) =
            if checked.is_null() && writer["review_base"]["upstream_floor"].is_null() {
                (
                    self.review_delta_base(base, head, prev),
                    self.reviews.join(format!("late-review-{head}.json")),
                )
            } else {
                if checked != &writer["review_base"]
                    || checked["head"] != head
                    || checked["base"] != base
                    || checked["observed_main"]
                        != self.git(&["rev-parse", "--verify", "refs/remotes/origin/main"])?
                {
                    return Ok(json!({"status":"base_stale", "head":head,
                    "reason":"base_stale: native review basis changed after preparation"}));
                }
                let diff_base = checked["diff_base"]
                    .as_str()
                    .ok_or("checked review delta missing")?;
                // A late verdict for the same head may have reviewed a different basis.
                let digest = Sha256::digest(checked.to_string().as_bytes());
                (
                    diff_base,
                    self.reviews
                        .join(format!("late-review-{head}-{digest:x}.json")),
                )
            };
        let rebase = &checked["rebase_review"];
        let saved = &writer["review"];
        let prev = prev.or_else(|| {
            let previous_head = rebase["previous_head"].as_str()?;
            (saved["head"] == previous_head).then_some((previous_head, saved["text"].as_str()?))
        });
        if let Some(result) = late_review::recover_with_python(
            &self.state,
            &pending,
            head,
            python.as_ref(),
            deadline,
        )? {
            return Ok(result);
        }
        if self.review_cli.is_empty() {
            return Err("review_interpreter_unavailable: no admitted review command".into());
        }
        self.reviews_started += 1;
        let tag = format!("{}-{}", &head[..8.min(head.len())], self.reviews_started);
        self.prepare_reviews_directory()?;
        let skill = self.skill("review").unwrap_or_default();
        let trusted_python = || self.helper_python(python.as_ref());
        // Every writer family of base..head (trailers, plus the served writer model) is excluded.
        let families = pg_worker_core::writer_families::writer_families(
            &self.cwd,
            base,
            head,
            &[super::WRITER_MODEL],
            &trusted_python,
        )?;
        let max_min = 60_u32;
        let brief_keys = self.gate_item_keys()?;
        let item = writer["item_key"].as_str().or(match brief_keys.as_slice() {
            [key] => Some(key.as_str()),
            _ => None,
        });
        let mut card = json!({"estimate_tokens":300000, "max_min":max_min, "stall_min":20,
            "repository_review_required":true, "review_workspace":true,
            "native_writer_run":self.run_id,
            "native_review_deadline_unix":deadline,
            "required_review_pair":self.review_override.is_none(),
            "diff_ref":{"repo":self.repo, "base":diff_base, "head":head}});
        if let Some(item) = item {
            card["item_key"] = json!(item);
        }
        if self.lab.enabled {
            self.lab_review_card(&mut card, diff_base, head)?;
        }
        let local_copy = pg_worker_core::work_copies::existing_run(&self.run_id, &self.cwd)
            .map_err(|error| error.to_string())?
            .filter(|row| row.head.as_deref() == Some(head))
            .filter(|row| {
                pg_worker_core::disk_runtime::disk_space(&row.path).is_ok_and(|space| {
                    pg_worker_core::work_disks::below_high_water(space)
                        && space.meets_floor(pg_worker_core::work_disks::MIN_FREE_BYTES, 0)
                })
            });
        let review_command = |mut command: std::process::Command| {
            if let Some(python) = &python {
                python.apply(&mut command);
            }
            if let Some(host) = writer["host"].as_str().filter(|host| !host.is_empty()) {
                command
                    .env("PLANGRAPH_HOST_NAME", host)
                    .env("PLANGRAPH_HOST", host);
                // Only the owning host has the proof for a head that needs an ancestry exception.
                let basis = &writer["review_base"];
                if local_copy.is_some() {
                    command.env("PLANGRAPH_PLACED_HOST", host);
                } else if basis["head"] == head
                    && matches!(basis["mode"].as_str(), Some("current" | "rebased"))
                {
                    command.env_remove("PLANGRAPH_PLACED_HOST");
                } else {
                    command.env("PLANGRAPH_PLACED_HOST", host);
                }
            }
            command
        };
        let muse_pin = self
            .review_override
            .as_ref()
            .and_then(|(id, _)| (crate::muse::leg()["id"] == id.as_str()).then(|| id.clone()));
        let native_route = if (self.review_override.is_none() || muse_pin.is_some())
            && super::review_route::uses_default_review_cli(&self.review_cli)
            && crate::muse::role_allowed("review")
            && crate::muse::executable().is_some()
            && pg_worker_core::env_check::has_cli("pg-spawnd")
        {
            match pg_worker_core::review_split::supervisor_review_route(&card, &families) {
                Ok(route) => route,
                Err(error) => {
                    let cause = super::review_route::infrastructure(
                        pg_worker_core::batch_steps::ReviewRouteStage::RoutePreview,
                        "supervisor_route_preview_failed",
                        &error,
                    );
                    return Ok(super::review_route::deferred(head, cause));
                }
            }
        } else {
            None
        };
        let native = super::review_route::selects_muse(
            native_route.as_ref(),
            self.review_override.as_ref().map(|(id, _)| id.as_str()),
        );
        if self.review_override.is_none() && !native {
            use super::review_route::ReviewPreflight;
            let preview = self.review_preflight(
                review_command(self.command(&self.review_cli[0])),
                &self.repo,
                &card,
                &families,
                deadline,
            )?;
            match preview {
                ReviewPreflight::Ready => {}
                ReviewPreflight::Empty(causes) => {
                    return Ok(json!({
                        "head": head,
                        "status": crate::native_writer::REVIEW_DEFERRED,
                        "causes": causes,
                    }));
                }
                ReviewPreflight::Deferred(cause) => {
                    return Ok(super::review_route::deferred(head, cause));
                }
            }
        }
        // Fixed prefix, the review skill as rules and the item context of the versioned
        // review brief, from the one renderer; the context carries the actual evidence.
        let mut context = self.brief_context(base, head);
        context["writer_run"] = json!({
            "review_dir": self.reviews,
            "writer_status_path": writer.get("writer_status_path"),
            "writer_slices_path": writer.get("writer_slices_path"),
        });
        let versioned =
            pg_worker_core::writer_families::render_review_brief(&context, "", &trusted_python)?;
        let prompt = self.review_prompt(
            (base, diff_base, rebase),
            head,
            prev,
            &families,
            &versioned,
            &skill,
        )?;
        let prompt_path = self.reviews.join(format!("review-{tag}.prompt.txt"));
        atomic_write_private(&prompt_path, prompt.as_bytes()).map_err(|e| e.to_string())?;
        if pg_worker_core::review_split::needs_review_parts(&self.cwd, base, head)? {
            card["diff_ref"]["base"] = json!(base);
            card["review_criteria_digest"] =
                json!(pg_worker_core::review_split::digest(self.brief.as_bytes()));
            if let Some(previous) = previous {
                card["review_previous_head"] = previous["head"].clone();
            }
            let prompt = self.review_prompt(
                (base, base, rebase),
                head,
                prev,
                &families,
                &versioned,
                &skill,
            )?;
            use pg_worker_core::review_split::{dispatch_review_parts_typed, ReviewPartsError};
            let group = match dispatch_review_parts_typed(
                &self.cwd,
                card,
                &prompt,
                &families,
                super::review_route::remaining(deadline)?.as_secs().max(1),
                false,
            ) {
                Ok(group) => group,
                Err(ReviewPartsError::Refused(cause)) => {
                    return Ok(super::review_route::deferred(head, cause));
                }
                Err(error) => return Err(error.into()),
            };
            let paths = crate::review_citation::diff_paths(&self.cwd, Some(base), head);
            let mut review = review_group::verdict_with_python(
                &self.state,
                &group,
                head,
                &paths,
                &families,
                &|| self.helper_python(python.as_ref()),
            )?;
            review["split_review"] = json!(true);
            review["exhausted_parts"] = json!(group["family_groups"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|family| family["exhausted_parts"]
                    .as_array()
                    .is_some_and(|parts| !parts.is_empty()))
                .map(
                    |family| json!({"group":family["seat_group"],"parts":family["exhausted_parts"]})
                )
                .collect::<Vec<_>>());
            return Ok(review);
        }
        use pg_worker_core::batch_steps::ReviewRouteStage::SeatLaunch;
        let launch_failure = |reason, diagnostic: &str| {
            Ok(super::review_route::deferred(
                head,
                super::review_route::infrastructure(SeatLaunch, reason, diagnostic),
            ))
        };
        let (record, stderr) = if native {
            let record = match pg_worker_core::review_split::dispatch_review_seats(
                &card,
                &prompt,
                &families,
                super::review_route::remaining(deadline)?.as_secs().max(1),
                false,
                muse_pin.as_deref(),
                self.review_override.is_none(),
            ) {
                Ok(record) => record,
                Err(error) if pg_worker_core::review_split::dispatch_prelaunch(&error) => {
                    return launch_failure("review_launch_transport_failed", &error);
                }
                Err(error) => return Err(error),
            };
            (record, String::new())
        } else {
            let serialized_card = card.to_string();
            let scoped =
                crate::adapter::scoped_spawn_command(self.review_cli[0].as_ref(), |program| {
                    self.command(program)
                })
                .map_err(|error| format!("cannot determine review spawn cgroup: {error}"));
            let scoped = match scoped {
                Ok(command) => command,
                Err(error) => return launch_failure("review_launch_transport_failed", &error),
            };
            let mut command = review_command(scoped);
            command
                .args(&self.review_cli[1..])
                .arg("--state")
                .arg(&self.state)
                .args(["spawn", "--card", &serialized_card, "--role", "review"])
                .args(families.iter().flat_map(|f| ["--exclude-family", f]));
            if let Some((leg, reason)) = &self.review_override {
                command.args([
                    "--leg",
                    leg,
                    "--override-reason",
                    reason,
                    "--no-fallthrough",
                ]);
            } else {
                command.arg("--seats");
            }
            let wait = super::review_route::remaining(deadline)?
                .as_secs()
                .saturating_sub(1);
            let printed = match super::review_route::capture(
                command
                    .arg("--prompt-file")
                    .arg(&prompt_path)
                    .args(["--wait", &wait.to_string(), "--json"])
                    .current_dir(&self.repo),
                deadline,
            ) {
                Ok(printed) => printed,
                Err(error) if error.starts_with("review_deadline:") => return Err(error),
                Err(error) => return launch_failure("review_launch_transport_failed", &error),
            };
            let stderr = String::from_utf8_lossy(&printed.stderr);
            let payload = printed_payload(&String::from_utf8_lossy(&printed.stdout));
            if let Some(cause) = payload
                .as_ref()
                .filter(|row| !is_seat_record(row))
                .and_then(|row| super::review_route::refusal(row, SeatLaunch))
            {
                return Ok(super::review_route::deferred(head, cause));
            }
            let record = payload.filter(is_seat_record);
            if printed.status.code() == Some(10) {
                let stderr_tail = record
                    .as_ref()
                    .and_then(|row| {
                        let seat = review_group::seats(row)
                            .ok()
                            .and_then(|seats| seats.first());
                        seat.unwrap_or(row)["stderr_tail"].as_str()
                    })
                    .unwrap_or_default();
                let diagnostic = stderr_tail.lines().chain(stderr.lines()).find(|line| {
                    line.strip_prefix("REVIEW ")
                        .and_then(|line| line.split_once(" FAIL client_missing "))
                        .is_some_and(|(tag, path)| {
                            !tag.is_empty()
                                && !tag.contains(char::is_whitespace)
                                && !path.trim().is_empty()
                        })
                });
                if let Some(line) = diagnostic {
                    return Ok(json!({"status":"client_missing","head":head,"reason":line}));
                }
                let detail = if stderr.trim().is_empty() {
                    stderr_tail.trim()
                } else {
                    stderr.trim()
                };
                return Err(format!("review CLI failed with exit code 10: {detail}"));
            }
            let record = record.ok_or_else(|| {
                format!(
                    "review run returned no record: {}",
                    pg_worker_core::redact::redact(stderr.trim())
                )
            })?;
            (record, stderr.into_owned())
        };
        if !is_seat_record(&record) {
            if let Some(cause) = super::review_route::refusal(&record, SeatLaunch) {
                return Ok(super::review_route::deferred(head, cause));
            }
        }
        let paths = crate::review_citation::diff_paths(&self.cwd, Some(&self.base_pin()), head);
        let group = if record["seat_group"].is_string() {
            Some(record.clone())
        } else {
            review_group::attached(&self.state, &record)?
        };
        let expected_leg = self.review_override.as_ref().map(|(leg, _)| leg.as_str());
        if expected_leg.is_some() && group.is_some() {
            return Err("pinned review returned a seat group".into());
        }
        let primary = match group.as_ref() {
            Some(group) => &review_group::seats(group)?[0],
            None => &record,
        };
        let live = group
            .as_ref()
            .map_or_else(|| late_review::live(&record), review_group::live);
        if live {
            let started = primary["started"]
                .as_f64()
                .unwrap_or_else(pg_worker_core::run::finalize::now);
            let mut request = json!({"head":head,"run_id":primary["run_id"],"expected_leg":expected_leg,
                "expected_end":started + f64::from(max_min * 60),"changed_paths":paths});
            if let Some(group) = group {
                let ids = review_group::run_ids(&group)?;
                // Keep only the original receipt identities. The finisher re-reads the
                // authoritative seat records before it judges any member.
                request["group"] = json!({"seat_group":group["seat_group"],
                    "pending_replacement":group["pending_replacement"],
                    "seats":ids.iter().map(|id| json!({"run_id":id})).collect::<Vec<_>>(),
                    "replaced_run":group["replaced_run"]});
                request["writer_families"] = json!(families);
                request["writer_run_id"] = json!(self.run_id);
            }
            late_review::save_pending(&pending, &request)?;
            let mut result = late_review::pending_result(&request);
            if let Err(error) = late_review::start(&self.state, &pending) {
                result["reason"] = json!(format!(
                    "{}; finisher launch failed: {error}",
                    result["reason"].as_str().unwrap_or("review_running")
                ));
            }
            return Ok(result);
        }
        if let Some(cause) = super::review_route::refusal(&record, SeatLaunch) {
            let settled = group.as_ref().map_or_else(
                || settled_seat(&record),
                |group| {
                    review_group::seats(group).is_ok_and(|seats| seats.iter().all(settled_seat))
                },
            );
            if settled {
                return Ok(super::review_route::deferred(head, cause));
            }
        }
        if primary["status"] != "completed"
            && group
                .as_ref()
                .is_none_or(|group| review_group::seats(group).is_ok_and(|seats| seats.len() == 1))
        {
            if let Some(weak) = crate::native_review_verdict::finalized_weak_review(primary, head) {
                return Ok(weak);
            }
            if let Some(reason) = primary["reason"].as_str() {
                if reason.starts_with("base_stale:") {
                    return Ok(json!({"status":"base_stale","head":head,"reason":reason,
                                     "run_id":primary["run_id"]}));
                }
            }
            if primary["head_sha"] == head
                && (primary["review_status"] == "no_verdict"
                    || matches!(primary["status"].as_str(), Some("stalled" | "timeout")))
            {
                return Ok(
                    json!({"head":head,"status":"no_verdict","verdict":"no_verdict",
                    "reason":primary["reason"],"run_id":primary["run_id"]}),
                );
            }
            return Err(format!(
                "review run incomplete: {} {stderr}",
                primary["reason"]
            ));
        }
        let mut verdict = match group {
            Some(group) => review_group::verdict_with_python(
                &self.state,
                &group,
                head,
                &paths,
                &families,
                &|| self.helper_python(python.as_ref()),
            )?,
            None => review_record_verdict(&self.state, &record, head, &paths, expected_leg)?,
        };
        let id = verdict["run_id"].as_str().unwrap_or("run-unknown");
        let path = self.reviews.join(format!("{tag}-{id}.txt"));
        let text = verdict["text"].as_str().unwrap_or_default();
        atomic_write_private(&path, text.as_bytes()).map_err(|e| e.to_string())?;
        verdict["path"] = json!(path);
        Ok(verdict)
    }
}
#[path = "native_writer_review_receipt.rs"]
mod receipt;
pub(crate) use receipt::review_record_verdict;
#[cfg(test)]
pub(super) use receipt::review_run_text;
pub(super) use receipt::scoped_review_record_verdict;

/// Read the supervisor's optional explicit review transport before interpreter admission.
pub(super) fn review_cli() -> Result<Vec<String>, String> {
    match std::env::var("PLANGRAPH_NATIVE_REVIEW_CLI") {
        Ok(text) => serde_json::from_str::<Vec<String>>(&text)
            .ok()
            .filter(|argv| !argv.is_empty())
            .ok_or_else(|| {
                "PLANGRAPH_NATIVE_REVIEW_CLI must be a non-empty JSON string array".into()
            }),
        Err(std::env::VarError::NotPresent) => Ok(Vec::new()),
        Err(error) => Err(format!("invalid PLANGRAPH_NATIVE_REVIEW_CLI: {error}")),
    }
}
/// Read the top-level JSON payload emitted by the review transport.
fn printed_payload(stdout: &str) -> Option<Value> {
    serde_json::from_str::<Value>(stdout.trim())
        .ok()
        .or_else(|| {
            let start = stdout.rfind("\n{")? + 1;
            serde_json::from_str::<Value>(stdout[start..].trim()).ok()
        })
}

/// Distinguish a launched seat receipt from a route or supervisor message.
fn is_seat_record(record: &Value) -> bool {
    record["run_id"].is_string() || record["seat_group"].is_string()
}

/// Require evidence that a seat attached to a launch refusal has already released ownership.
fn settled_seat(record: &Value) -> bool {
    let receipt = if record["status"] == "review_route_refusal" {
        &record["seat"]
    } else {
        record
    };
    pg_worker_core::run_finished(receipt).unwrap_or(false)
}
