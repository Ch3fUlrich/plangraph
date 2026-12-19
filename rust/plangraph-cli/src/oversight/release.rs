//! Host release and profile observations for the attended inbox.
use super::finding::{Severity, Signal};
use super::{inbox, Clock, Store, SystemClock};
use std::path::Path;

/// Deliver one release finding per host, revision and step, counting repeat observations.
pub(crate) fn release_failure(
    home: &Path,
    host: &str,
    sha: &str,
    step: &str,
    error: &str,
) -> Result<(), String> {
    let subject = format!("{sha}:{step}");
    let mut signal = Signal::new(&subject, Severity::Warn, &format!("{sha} {step}: {error}"));
    signal.evidence = serde_json::json!({"host": host, "sha": sha, "step": step, "error": error});
    release_observation(home, host, "host-sync", vec![signal], false)
}

/// Close release failures and retire any promotion finding after a healthy rollout.
pub(crate) fn release_recovered(home: &Path, host: &str) -> Result<(), String> {
    release_observation(home, host, "host-sync", Vec::new(), true)?;
    release_observation(home, host, "host-sync.process-reader", Vec::new(), true)
}

/// Publish worker profile drift without fencing an otherwise healthy binary release.
pub fn host_profile_observation(
    home: &Path,
    host: &str,
    findings: Vec<String>,
) -> Result<(), String> {
    let signals = findings
        .into_iter()
        .map(|message| {
            use sha2::{Digest, Sha256};
            let subject = format!("profile:{:x}", Sha256::digest(message.as_bytes()));
            Signal::new(&subject, Severity::Warn, &message)
        })
        .collect();
    release_observation(home, host, "host-profile", signals, true)
}

/// Apply a release observation through the shared finding lifecycle.
fn release_observation(
    home: &Path,
    host: &str,
    check: &str,
    signals: Vec<Signal>,
    complete: bool,
) -> Result<(), String> {
    let store = Store::new(&home.join(".local/state/plangraph/oversight"));
    let reading = inbox::Reading {
        host,
        check,
        probe: None,
        dedup: "<host>:<check>:<normalized reason>",
        to: &["attended-impl".into()],
        now: SystemClock.now(),
        period: 0,
        clear_after: 1,
    };
    store.edit(|inbox| {
        inbox.observe_with_coverage(&reading, signals, complete);
        Ok(())
    })
}
