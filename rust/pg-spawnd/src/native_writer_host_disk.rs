//! Confirm native writer disk-floor refusals using host filesystem counters.
use super::{DiskSample, Host};
use pg_worker_core::{
    disk_runtime::disk_usage, lockfile::lock_with_retry, run::record_io::atomic_write_private,
};
use std::{fs, io, path::Path, time::Duration};

const ALERT_BYTES: u64 = 20_000_000_000;
const WINDOW_SECONDS: u64 = 3600;

/// Confirm each low reading and report at most one contradiction per floor check.
fn confirm(
    floor_gib: u64,
    sample: impl Fn() -> Result<DiskSample, String>,
    mut recheck: impl FnMut(&Path) -> io::Result<u64>,
    contradiction: impl FnOnce(&DiskSample, u64),
) -> Result<(), String> {
    let mut report = Some(contradiction);
    // After a recovered reading, sample once more in case another filesystem is now limiting.
    for _ in 0..2 {
        let mut low = sample()?;
        let Err(refusal) = low.require(floor_gib) else {
            return Ok(());
        };
        let Ok(available) = recheck(&low.path) else {
            return Err(refusal);
        };
        if available > ALERT_BYTES {
            if let Some(report) = report.take() {
                report(&low, available);
            }
        }
        low.bytes = available;
        low.require(floor_gib)?;
    }
    Ok(())
}

/// Store the three most recent contradictory readings and alert at the third in one hour.
fn record(state: &Path, now: u64) -> Result<bool, Box<dyn std::error::Error>> {
    let _lock = lock_with_retry(
        &state.join("disk-floor-watchdog.lock"),
        Duration::from_secs(1),
        &mut rand::rng(),
    )?;
    let path = state.join("disk-floor-watchdog.json");
    let mut times: Vec<u64> = match fs::read(&path) {
        Ok(data) => serde_json::from_slice(&data)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error.into()),
    };
    times.retain(|at| *at <= now && now - *at < WINDOW_SECONDS);
    let alert = times.len() == 2;
    times.push(now);
    let recent = &times[times.len().saturating_sub(3)..];
    atomic_write_private(&path, &serde_json::to_vec(recent)?)?;
    Ok(alert)
}

impl Host {
    /// Recheck a low host reading and log a repeated contradiction with its limiting path.
    pub(super) fn confirm_disk_floor(
        &self,
        floor_gib: u64,
        sample: impl Fn() -> Result<DiskSample, String>,
    ) -> Result<(), String> {
        confirm(floor_gib, sample, disk_usage, |low, available| {
            let now = chrono::Utc::now().timestamp().max(0) as u64;
            match record(&self.state, now) {
                Ok(true) => eprintln!(
                    "DISK-LOW-CONTRADICTION run={} path={:?} reported_bytes={} available_bytes={available} readings_per_hour>=3",
                    self.run_id, low.path, low.bytes
                ),
                Ok(false) => {}
                Err(error) => eprintln!("disk-floor watchdog unavailable: {error}"),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Alerts fire once per burst and can fire again after earlier readings expire.
    #[test]
    fn disk_floor_watchdog_alerts_on_third_contradiction_in_an_hour() {
        let state = tempfile::tempdir().unwrap();
        for (at, alert) in [
            (0, false),
            (1, false),
            (2, true),
            (3, false),
            (3603, false),
            (3604, false),
            (3605, true),
        ] {
            assert_eq!(record(state.path(), at).unwrap(), alert, "time={at}");
        }
    }

    /// A confirmed stop includes the named path and the newly observed number of bytes.
    #[test]
    fn disk_floor_retains_the_path_and_confirmed_bytes_when_space_is_low() {
        let result = confirm(
            2,
            || Ok(DiskSample::fixture(1)),
            |_| Ok(17),
            |_, _| panic!("a confirmed low reading is not a contradiction"),
        );
        assert_eq!(
            result.unwrap_err(),
            "disk_low: need 2 GiB free at fixture-worktree; available_bytes=17"
        );
    }

    /// A contradictory low reading cannot stop a writer whose paths both pass on recheck.
    #[test]
    fn disk_floor_confirms_a_refusal_on_the_named_filesystem() {
        let first = DiskSample::fixture(1);
        let path = first.path;
        let probes = std::cell::Cell::new(0);
        let unverified = 1 << 30;
        let verified = 40 << 30;
        let mut observed = None;
        let sample = || {
            let bytes = if probes.replace(probes.get() + 1) == 0 {
                unverified
            } else {
                verified
            };
            Ok(DiskSample {
                path: path.clone(),
                bytes,
            })
        };
        let result = confirm(
            5,
            sample,
            |named| {
                assert_eq!(named, path);
                Ok(verified)
            },
            |low, free| observed = Some((low.path.clone(), low.bytes, free)),
        );
        assert_eq!(result, Ok(()));
        assert_eq!(observed, Some((path, unverified, verified)));
        assert_eq!(probes.get(), 2);
    }

    /// Confirm the follow-up sample even when a different filesystem becomes limiting.
    #[test]
    fn disk_floor_confirms_the_new_limiting_filesystem() {
        let worktree = Path::new("fixture-worktree");
        let cargo = Path::new("fixture-cargo");
        let ample = 40 << 30;
        for available_on_cargo in [0, ample] {
            let readings = std::cell::RefCell::new([worktree, cargo].into_iter());
            let mut rechecked = Vec::new();
            let mut alerts = Vec::new();
            let result = confirm(
                5,
                || {
                    let path = readings.borrow_mut().next().expect("unexpected sample");
                    Ok(DiskSample {
                        path: path.into(),
                        bytes: 1 << 30,
                    })
                },
                |path| {
                    rechecked.push(path.to_path_buf());
                    Ok(if path == cargo {
                        available_on_cargo
                    } else {
                        ample
                    })
                },
                |sample, _| alerts.push(sample.path.clone()),
            );
            if available_on_cargo == 0 {
                assert_eq!(
                    result.unwrap_err(),
                    "disk_low: need 5 GiB free at fixture-cargo; available_bytes=0"
                );
            } else {
                assert_eq!(result, Ok(()));
            }
            assert_eq!(rechecked, [worktree, cargo]);
            assert_eq!(alerts, [worktree]);
        }
    }
}
