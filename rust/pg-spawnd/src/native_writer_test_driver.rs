// Shared fixture in the native writer test module.

/// Terminal recovery skips worktree inspection after a Git configuration gate failure.
#[test]
fn terminal_gitconfig_failure_preserves_the_gate_reason() {
    let mut driver = Fake {
        calls: vec![None],
        dirty_after_turn: true,
        ..Default::default()
    };
    let gate = "GATEFAIL fixture Git configuration changed";
    let record = finish(
        &mut driver,
        json!({"gitconfig_gate_failure":gate,"base_sha":"base"}),
        Err((7, gate.into())),
    );
    assert_eq!(record["reason"], gate);
    assert_eq!(record["status"], "failed");
    assert!(record["recovery_error"].is_null());
    assert!(driver.alpha_heads.is_empty());
    assert_eq!(driver.last_saved, record);
}

#[derive(Default)]
struct Fake {
    round_state: Option<std::path::PathBuf>,
    calls: Vec<Option<String>>,
    heads: usize,
    stale: bool,
    prepare_error: Option<&'static str>,
    disk: u64,
    disk_after_prepare: Option<u64>,
    gates: bool,
    pre_review_passes: bool,
    failures: usize,
    refreshes: usize,
    refresh_error: bool,
    stop_on_refresh: bool,
    prompts: Vec<String>,
    skill: Option<String>,
    /// Verdict and HIGH count of each review run, in order; then ACCEPT.
    verdicts: Vec<(&'static str, usize)>,
    distinct_review_paths: bool,
    /// Head a review run reports instead of the requested one.
    review_head: Option<&'static str>,
    head_after_review: Option<&'static str>,
    dirty_after_review: bool,
    dirty_after_turn: bool,
    /// Fast-check runs that fail before the first green one.
    fast_failures: usize,
    check_fix_lines: usize,
    statuses: Vec<&'static str>,
    malformed_slices: std::cell::Cell<usize>,
    scope_addition: bool,
    stop_on_fast_checks: bool,
    /// HEAD seen at each call count (indexed by calls so far, the last entry repeats); overrides the default.
    head_script: Vec<&'static str>,
    /// Turns after which HEAD is still the base (no commit yet).
    uncommitted_turns: usize,
    /// Number of turns whose commit hook refuses a Python addition.
    python_refusals: usize,
    language_refusal_error: Option<&'static str>,
    /// When false, green fast checks leave no stamp.
    stamps: bool,
    stamped: Vec<String>,
    reviews: Vec<Option<serde_json::Value>>,
    defer_review_on: Option<usize>,
    steer_after_review: bool,
    review_delay: std::time::Duration,
    fail_first_review: bool,
    review_refusal: Option<&'static str>,
    pushed: Vec<String>,
    alpha_heads: Vec<String>,
    push_failures: usize,
    push_error: Option<&'static str>,
    /// Turns from this call number on return the Codex usage-limit error.
    quota_from: Option<usize>,
    quota_booked: Vec<crate::native_writer::quota::Limit>,
    /// When set, `prepare_context` builds an index per commit; `context_error` refuses it.
    index: bool,
    context_error: bool,
    /// The context build with this 1-based number and every later one fails.
    context_fail_from: Option<usize>,
    contexts: Vec<String>,
    /// The last saved record, and its `nav_index` as saved when each turn started.
    last_saved: serde_json::Value,
    turn_indexes: Vec<serde_json::Value>,
    slice_refusal: Option<&'static str>,
    memory: Option<serde_json::Value>,
    memory_brief: Option<String>,
}
impl Driver for Fake {
    fn round_state(&self) -> Option<&std::path::Path> {
        self.round_state.as_deref()
    }
    fn prepare(&mut self) -> Result<String, String> {
        if let Some(reason) = self.prepare_error {
            return Err(reason.into());
        }
        if self.stale {
            Err("stale base".into())
        } else {
            if let Some(disk) = self.disk_after_prepare {
                self.disk = disk;
            }
            Ok("base".into())
        }
    }
    fn refresh_base(&mut self) -> Result<String, String> {
        self.refreshes += 1;
        if self.stop_on_refresh {
            return Err(crate::writer_control::STOPPED.into());
        }
        if self.refresh_error {
            return Err("merge conflict".into());
        }
        Ok("fresh-base".into())
    }
    fn disk_free(&mut self) -> Result<crate::native_writer::DiskSample, String> {
        Ok(crate::native_writer::DiskSample::fixture(self.disk))
    }
    fn prepare_context(&mut self, commit: &str) -> Result<Option<serde_json::Value>, String> {
        self.contexts.push(commit.into());
        if self.context_error
            || self
                .context_fail_from
                .is_some_and(|from| self.contexts.len() >= from)
        {
            return Err("unresolved reference demo.rs::gone".into());
        }
        Ok(self
            .index
            .then(|| json!({"index_identity": format!("idx-{commit}"), "index_commit": commit})))
    }
    fn execute(&mut self, session: Option<&str>, prompt: &str) -> Result<String, String> {
        self.turn_indexes.push(self.last_saved["nav_index"].clone());
        self.calls.push(session.map(str::to_owned));
        self.prompts.push(prompt.into());
        if !self.statuses.is_empty() {
            let path = self.last_saved["writer_status_path"].as_str().unwrap();
            std::fs::write(path, self.statuses.remove(0)).unwrap();
        }
        if self.calls.len() <= self.failures {
            return Err("codex killed: SIGKILL".into());
        }
        if self.quota_from.is_some_and(|from| self.calls.len() >= from) {
            return Err(crate::native_writer::quota::classify(
                "You've hit your usage limit. Or try again at Nov 27th, 2026 8:24 PM.",
            )
            .unwrap()
            .error());
        }
        Ok("same-session".into())
    }
    fn memory_brief(&self) -> Option<String> {
        self.memory_brief.clone()
    }
    fn submit_memory(&self) -> Option<serde_json::Value> {
        self.memory.clone()
    }
    fn head(&mut self) -> Result<String, String> {
        self.heads += 1;
        if let Some(head) = self.head_after_review.filter(|_| !self.reviews.is_empty()) {
            return Ok(head.into());
        }
        if let Some(head) = self
            .head_script
            .get(self.calls.len())
            .or(self.head_script.last())
        {
            return Ok((*head).into());
        }
        // Every writer turn after the uncommitted ones commits: the head changes per turn.
        Ok(
            if self.calls.is_empty() || self.calls.len() <= self.uncommitted_turns {
                "base".into()
            } else if self.calls.len() <= self.uncommitted_turns + 1 {
                "final-head".into()
            } else {
                format!("final-head-{}", self.calls.len())
            },
        )
    }
    fn language_refusal(&self) -> Result<Option<String>, String> {
        if let Some(error) = self.language_refusal_error {
            return Err(error.into());
        }
        Ok((self.calls.len() <= self.python_refusals).then(|| {
            "FAIL existing.py: Python lines are frozen (D-7207). Port to Rust and delete the Python implementation. A caller line needs Python-Edit: port example.".into()
        }))
    }
    fn has_commits_beyond(&mut self, base: &str, head: &str) -> Result<bool, String> {
        Ok(base != head)
    }
    fn tracked_changes(&mut self) -> Result<bool, String> {
        Ok(
            (self.python_refusals > 0 && self.calls.len() <= self.python_refusals)
                || (self.dirty_after_turn && !self.calls.is_empty())
                || (self.dirty_after_review && !self.reviews.is_empty()),
        )
    }
    fn collect_alpha(&mut self, head: &str) -> Result<Option<Value>, String> {
        self.alpha_heads.push(head.into());
        Ok(Some(json!({"writer": head, "state": "integrated"})))
    }
    fn fast_checks(&mut self, head: &str) -> Result<(), String> {
        if self.fast_failures > 0 {
            self.fast_failures -= 1;
            return Err("check_file_size.py: too large".into());
        }
        if self.stop_on_fast_checks {
            return Err(crate::writer_control::STOPPED.into());
        }
        if self.stamps {
            self.stamped.push(head.into());
        }
        Ok(())
    }
    fn stamped(&mut self, head: &str) -> bool {
        self.stamped.iter().any(|h| h == head)
    }
    fn review(
        &mut self,
        head: &str,
        previous: Option<&serde_json::Value>,
    ) -> Result<serde_json::Value, String> {
        self.reviews.push(previous.cloned());
        if !self.review_delay.is_zero() {
            std::thread::sleep(self.review_delay);
        }
        if let Some(reason) = self.review_refusal {
            return Err(reason.into());
        }
        if self.fail_first_review && self.reviews.len() == 1 {
            return Err("temporary route preview failure".into());
        }
        if self
            .defer_review_on
            .is_some_and(|call| self.reviews.len() >= call)
        {
            return Ok(json!({"status":"deferred_to_batch_seat","head":head,
                "cause":{"kind":"policy","stage":"route_preview","reason":"no_eligible_review_route",
                    "reasons":[{"leg":"mimo-v2.6-pro","reason":"repository_review_tools_unavailable"},
                               {"leg":"agy-gemini-4-hydrogen-high","reason":"limited"}]}}));
        }
        let (verdict, high) = if self.verdicts.is_empty() {
            ("ACCEPT", 0)
        } else {
            self.verdicts.remove(0)
        };
        let finding = if self.distinct_review_paths {
            format!("HIGH fixture{}.rs:1 - finding\n", self.reviews.len())
        } else {
            "HIGH a.rs:1 - finding\n".to_owned()
        };
        let text = format!("{}VERDICT: {verdict}\n", finding.repeat(high));
        Ok(
            json!({"verdict":verdict, "head":self.review_head.unwrap_or(head),
            "run_id":format!("run-review{}", self.reviews.len()), "text":text}),
        )
    }
    fn small_check_fix(&self, _: &str, _: &str) -> bool {
        (1..=50).contains(&self.check_fix_lines)
    }

    fn pending_steer(&self, record: &Value) -> Result<Vec<crate::native_steer::Message>, String> {
        if self.steer_after_review && self.reviews.len() == 1 && self.calls.len() == 1 {
            return serde_json::from_value(json!([{
                "id": 1, "message": "Check the fixture", "queued_at": "fixture"
            }]))
            .map_err(|error| error.to_string());
        }
        if self.scope_addition
            && record["scope_admissions"].is_null()
            && record["pre_review_gate_failure"].is_object()
        {
            return serde_json::from_value(json!([{
                "id": 1, "message": "Apply the authorized item addition", "queued_at": "fixture",
                "admission": {"decision":"D-1", "add_items":["demo:ADMITTED"]}
            }]))
            .map_err(|error| error.to_string());
        }
        Ok(Vec::new())
    }

    fn pre_review_gates(&mut self) -> Result<(), String> {
        if self.pre_review_passes {
            Ok(())
        } else {
            self.gates()
        }
    }

    fn gates(&mut self) -> Result<(), String> {
        if self.scope_addition && self.last_saved["scope_admissions"].is_null() {
            return Err("Plan-Item outside writer brief: demo:ADMITTED".into());
        }
        if self.gates {
            Ok(())
        } else {
            Err("gate failed".into())
        }
    }
    fn push(&mut self, head: &str) -> Result<Option<String>, String> {
        self.pushed.push(head.into());
        if self.pushed.len() <= self.push_failures {
            return Err(self
                .push_error
                .unwrap_or("pre-push: fixture scrub hit")
                .into());
        }
        Ok(Some("refs/heads/lane/fixture".into()))
    }
    fn push_for_review(&mut self, head: &str) -> Result<Option<String>, String> {
        self.push(head)
    }
    fn record_quota(&mut self, limit: &crate::native_writer::quota::Limit) -> Result<(), String> {
        self.quota_booked.push(limit.clone());
        Ok(())
    }
    fn define_writer_slices(&self, _record: &Value, head: &str) -> Result<Option<Value>, String> {
        if let Some(reason) = self.slice_refusal {
            return Err(reason.into());
        }
        let remaining = self.malformed_slices.get();
        if remaining == 0 {
            return Ok(None);
        }
        assert_eq!(
            self.last_saved["final_head"], head,
            "persist the writer head before reading slices"
        );
        assert_eq!(
            self.last_saved["session_id"], "same-session",
            "persist the session needed to resume if slice registration is interrupted"
        );
        self.malformed_slices.set(remaining - 1);
        Err("malformed writer slices: missing description How:".into())
    }

    fn save(&mut self, record: &serde_json::Value) -> Result<(), String> {
        self.last_saved = record.clone();
        Ok(())
    }
    fn skill(&mut self, _: &str) -> Result<String, String> {
        self.skill.clone().ok_or_else(|| "skill unavailable".into())
    }
}
fn fake() -> Fake {
    Fake {
        disk: 5,
        gates: true,
        stamps: true,
        ..Fake::default()
    }
}
