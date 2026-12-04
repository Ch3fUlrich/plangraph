use super::{reading::age, RunClass};
use serde::{Deserialize, Serialize};

/// Only affirmative, fresh evidence satisfies a required capability.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Capabilities {
    pub checked_at: u64,
    pub sandbox_ok: Option<bool>,
    pub tools_ok: Option<bool>,
    pub tokens_ok: Option<bool>,
    pub trust_ok: Option<bool>,
    pub keeper_ok: Option<bool>,
    pub cargo_tools_ok: Option<bool>,
    pub python_ok: Option<bool>,
    /// The spawn state (run root) accepts a new file.
    pub run_root_ok: Option<bool>,
    /// The Cargo target directory accepts a new file.
    pub target_dir_ok: Option<bool>,
}

impl Capabilities {
    pub(crate) fn require(&self, class: RunClass, now: u64) -> Result<(), String> {
        age(now, self.checked_at, "readiness")?;
        for (required, observed, label) in [
            (class.uses_harness(), self.sandbox_ok, "sandbox"),
            (class.uses_harness(), self.tools_ok, "tools"),
            (class.uses_harness(), self.tokens_ok, "tokens"),
            // Hook trust gates runs that edit and run hooks; review and research stay placeable.
            (class.needs_trust(), self.trust_ok, "trust"),
            (true, self.run_root_ok, "run root writable"),
            (class.builds(), self.target_dir_ok, "cargo target writable"),
            (class.needs_keeper(), self.keeper_ok, "keeper"),
            (class.builds(), self.cargo_tools_ok, "cargo tools"),
            (
                matches!(class, RunClass::PythonTask | RunClass::PytestShard),
                self.python_ok,
                "python tools",
            ),
        ] {
            if required && observed != Some(true) {
                return Err(format!("{label} capability unavailable"));
            }
        }
        Ok(())
    }
}
