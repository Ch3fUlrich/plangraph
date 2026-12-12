//! Restart fixture for a writer that crashes on its second turn.
use super::*;

pub(super) struct CrashOnSecond<'a> {
    pub(super) inner: &'a mut Fake,
}
impl Driver for CrashOnSecond<'_> {
    fn prepare(&mut self) -> Result<String, String> {
        self.inner.prepare()
    }
    fn refresh_base(&mut self) -> Result<String, String> {
        self.inner.refresh_base()
    }
    fn disk_gb(&mut self) -> Result<u64, String> {
        self.inner.disk_gb()
    }
    fn execute(&mut self, session: Option<&str>, prompt: &str) -> Result<String, String> {
        let result = self.inner.execute(session, prompt);
        if self.inner.calls.len() == 2 {
            return Err("codex killed: SIGKILL".into());
        }
        result
    }
    fn head(&mut self) -> Result<String, String> {
        self.inner.head()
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
    fn save(&mut self, record: &serde_json::Value) -> Result<(), String> {
        self.inner.save(record)
    }
}
