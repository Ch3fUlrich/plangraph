//! Upstream main refresh for native writer admission.
use super::{exact_ref, Admission, Host, ORIGIN_MAIN, TIMEOUT};
use crate::base_admission::{lacks_origin, MISSING_MAIN};

const MAIN: &str = "refs/heads/main";

impl Host {
    /// Refresh origin/main or distinguish an absent upstream from a failed fetch.
    pub(super) fn refresh_main(&self, admission: &Admission) -> Result<(), String> {
        let refspec = format!("+{MAIN}:{ORIGIN_MAIN}");
        let Err(fetch_error) = self.admission_git(
            admission,
            "fetch origin/main",
            &["fetch", "--no-write-fetch-head", "origin", &refspec],
        ) else {
            return Ok(());
        };
        if fetch_error.starts_with(TIMEOUT) {
            return Err(fetch_error);
        }
        let remotes = self.admission_git(admission, "look up origin", &["remote"])?;
        if lacks_origin(&remotes) {
            return Err(MISSING_MAIN.into());
        }
        match self.admission_git(
            admission,
            "look up origin/main",
            &["ls-remote", "--heads", "origin", MAIN],
        ) {
            Ok(refs) if exact_ref(&refs, MAIN).is_none() => Err(MISSING_MAIN.into()),
            Err(error) if error.starts_with(TIMEOUT) => Err(error),
            _ => Err(fetch_error),
        }
    }
}
