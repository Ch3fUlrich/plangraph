//! Restart fixture for a writer that crashes on its second turn.
use super::*;

pub(super) struct CrashOnSecond<'a> {
    pub(super) inner: &'a mut Fake,
    pub(super) dirty_after_crash: bool,
}
impl Driver for CrashOnSecond<'_> {
    fn prepare(&mut self) -> Result<String, String> {
        self.inner.prepare()
    }
    fn refresh_base(&mut self) -> Result<String, String> {
        self.inner.refresh_base()
    }
    fn disk_free(&mut self) -> Result<crate::native_writer::DiskSample, String> {
        self.inner.disk_free()
    }
    fn execute(&mut self, session: Option<&str>, prompt: &str) -> Result<String, String> {
        let result = self.inner.execute(session, prompt);
        if self.inner.calls.len() == 2 {
            return Err("codex killed: SIGKILL".into());
        }
        if self.inner.calls.len() == 3 && session.is_none() {
            return result.map(|_| "replacement-session".into());
        }
        result
    }
    fn head(&mut self) -> Result<String, String> {
        self.inner.head()
    }
    fn tracked_changes(&mut self) -> Result<bool, String> {
        Ok(self.dirty_after_crash && self.inner.calls.len() >= 2)
    }
    fn collect_alpha(&mut self, head: &str) -> Result<Option<Value>, String> {
        self.inner.collect_alpha(head)
    }
    fn has_commits_beyond(&mut self, base: &str, head: &str) -> Result<bool, String> {
        self.inner.has_commits_beyond(base, head)
    }
    fn fast_checks(&mut self, head: &str) -> Result<(), String> {
        self.inner.fast_checks(head)
    }
    fn stamped(&mut self, head: &str) -> bool {
        self.inner.stamped(head)
    }
    fn review(
        &mut self,
        head: &str,
        previous: Option<&serde_json::Value>,
    ) -> Result<serde_json::Value, String> {
        self.inner.review(head, previous)
    }
    fn gates(&mut self) -> Result<(), String> {
        self.inner.gates()
    }
    /// Keep publication observable through the crash fixture.
    fn push(&mut self, head: &str) -> Result<Option<String>, String> {
        self.inner.push(head)
    }
    fn save(&mut self, record: &serde_json::Value) -> Result<(), String> {
        self.inner.save(record)
    }
}

/// A crashed fix that changed tracked files or committed an incomplete head stays held.
#[test]
fn changed_review_fixes_cannot_relaunch_or_publish_after_a_crash() {
    for (crash_head, dirty) in [("partial-fix", false), ("reviewed", true)] {
        let mut driver = Fake {
            verdicts: vec![("REQUEST_CHANGES", 2)],
            head_script: vec!["base", "reviewed", crash_head],
            ..fake()
        };
        let mut wrapped = CrashOnSecond {
            inner: &mut driver,
            dirty_after_crash: dirty,
        };
        let record = run(&mut wrapped, json!({}), "brief");
        assert_eq!(record["exit_code"], 6, "{record}");
        assert_eq!(record["writer_fix_round"]["status"], "running");
        assert_eq!(record["final_head"], crash_head);
        if dirty {
            assert_eq!(record["reason"], "uncommitted_edits");
            assert!(record["terminal_error"]
                .as_str()
                .is_some_and(|error| error.contains("codex killed: SIGKILL")));
        }
        assert_eq!(driver.calls, [None, Some("same-session".into())]);
        assert_eq!(driver.reviews.len(), 1);
        assert!(driver.pushed.is_empty() && driver.alpha_heads.is_empty());
    }
}
