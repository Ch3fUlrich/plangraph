//! The admission of one writer launch: a check of its keys against the live runs of the one
//! state path the entry point resolved.

use crate::lane_guard::{admit, check_keys, Observed, Refusal};
#[cfg(target_os = "linux")]
use pg_worker_core::lockfile::{lock_with_retry, LockGuard};
use std::path::Path;
#[cfg(target_os = "linux")]
use std::{io, time::Duration};

/// One writer launch to admit.
pub struct LaunchRequest<'a> {
    pub prompt: &'a str,
    /// Keys the launch card names besides the brief's own.
    pub extra: &'a [String],
    /// The one state path of the entry point.
    pub state: &'a Path,
}

/// Check the keys of the prompt (typed batch members, or the statements of a plain brief) and of
/// the card against the live runs of `state`. Returns the admitted keys, to be written into the
/// card that registers the run.
pub fn admit_launch(request: &LaunchRequest) -> Result<Vec<String>, Refusal> {
    admit(
        request.prompt,
        request.extra,
        &Observed {
            state: request.state.to_owned(),
        },
    )
}

/// Reserve admission until the writer publishes its run record with the checked keys.
#[cfg(target_os = "linux")]
pub fn reserve_launch(state: &Path) -> io::Result<LockGuard> {
    std::fs::create_dir_all(state)?;
    lock_with_retry(
        &state.join("lane-admission.lock"),
        Duration::from_secs(60),
        &mut rand::rng(),
    )
    .map_err(|error| io::Error::other(format!("lane_admission_unavailable: {error}")))
}

/// Check a native or fleet writer's keys against host runs and Keeper. Only Keeper's
/// refusal can be overridden. Return the reason to be saved if the override was used.
pub fn check_writer_lanes(
    state: &Path,
    repo: Option<&Path>,
    keys: &[String],
    reason: Option<&str>,
    keeper: impl FnOnce(&[String], Option<&Path>, Option<&str>) -> Result<bool, Refusal>,
) -> Result<Option<String>, Refusal> {
    check_keeper_lanes(repo, keys, reason, |keys, repo, reason| {
        check_keys(
            keys,
            &Observed {
                state: state.to_owned(),
            },
        )?;
        keeper(keys, repo, reason)
    })
}

/// Apply the shared override grammar and check remote lane ownership through Keeper.
pub(crate) fn check_keeper_lanes(
    repo: Option<&Path>,
    keys: &[String],
    reason: Option<&str>,
    keeper: impl FnOnce(&[String], Option<&Path>, Option<&str>) -> Result<bool, Refusal>,
) -> Result<Option<String>, Refusal> {
    let reason = reason.map(str::trim);
    if reason.is_some_and(|reason| reason.is_empty() || reason.chars().any(char::is_control)) {
        return Err(Refusal {
            code: "batch_input",
            message: "lane override requires a nonblank single-line reason".into(),
        });
    }
    let overridden = keeper(keys, repo, reason)?;
    Ok(reason.filter(|_| overridden).map(str::to_owned))
}
