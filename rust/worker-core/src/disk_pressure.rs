//! Fast free-space sampling and hysteresis for local build admission.
use crate::{lockfile, run::record_io};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, env, fs, io, path::Path};

const FILE: &str = "disk-build-pressure.json";
const HORIZON_S: u128 = 600;
const MAX_SAMPLE_GAP_S: u64 = 60;
/// Host-link rule for changes in build pressure.
pub const RULE: &str = "disk-build-pressure";

#[derive(Clone, Copy)]
pub struct Limits {
    floor: u64,
    hold: u64,
    resume: u64,
}

impl Limits {
    /// Set the hard floor, immediate hold line and higher recovery line in bytes.
    pub fn new(floor: u64, hold: u64, resume: u64) -> io::Result<Self> {
        if floor == 0 || floor >= hold || hold >= resume {
            return Err(io::Error::other(
                "disk pressure requires 0 < floor < hold < resume",
            ));
        }
        Ok(Self {
            floor,
            hold,
            resume,
        })
    }

    /// Read the host's configured thresholds.
    pub fn configured() -> io::Result<Self> {
        let gib = |key, default: u64| {
            let value = match env::var(key) {
                Ok(value) => value.parse::<u64>().map_err(io::Error::other)?,
                Err(env::VarError::NotPresent) => default,
                Err(error) => return Err(io::Error::other(error)),
            };
            value
                .checked_mul(1 << 30)
                .ok_or_else(|| io::Error::other(format!("{key} is too large")))
        };
        Self::new(
            gib("PG_DISK_FLOOR_GIB", 5)?,
            gib("PG_DISK_HOLD_GIB", 10)?,
            gib("PG_DISK_RESUME_GIB", 15)?,
        )
    }
}

#[derive(Clone, Copy, Deserialize, Serialize)]
struct Device {
    at: u64,
    free: u64,
    held_since: Option<u64>,
    alarm: bool,
}

#[derive(Default, Deserialize, Serialize)]
pub struct Snapshot {
    devices: BTreeMap<u64, Device>,
    #[serde(default)]
    events: Vec<Event>,
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Status {
    Hold,
    Resume,
    Alarm,
}

#[derive(Deserialize, Serialize)]
struct Event {
    device: u64,
    status: Status,
    free_bytes: u64,
    observed_at: u64,
}

impl Snapshot {
    /// Whether admission is still held on at least one observed work filesystem.
    pub fn cleanup_needed(&self) -> bool {
        self.devices
            .values()
            .any(|sample| sample.held_since.is_some())
    }

    /// Queue transition alerts through the existing host-link delivery path.
    #[cfg(target_os = "linux")]
    pub fn publish(&self, state: &Path) -> io::Result<()> {
        if self.events.is_empty() {
            return Ok(());
        }
        let host = crate::host_link::disk_hygiene_alert_host()?;
        for event in &self.events {
            let mut row = serde_json::to_value(event)?;
            row["rule"] = RULE.into();
            row["item_key"] =
                "plangraph:LE-DISK-FILL-RATE-NOT-WATCHED-BUILDS-NOT-HELD-BEFORE-THE-FLOOR".into();
            // Hold and alarm can be emitted from the same sample.
            let time = std::time::Duration::new(
                event.observed_at,
                u32::from(event.status == Status::Alarm),
            );
            crate::host_link::enqueue_disk_hygiene(state, time, &host, row)?;
        }
        Ok(())
    }
}

/// Read missing state as an unsampled host and retain any established hold across restarts.
fn read(state: &Path) -> io::Result<Snapshot> {
    match fs::read(state.join(FILE)) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::other),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Snapshot::default()),
        Err(error) => Err(error),
    }
}

/// Apply one set of device measurements and preserve holds for unavailable devices.
pub fn record(
    state: &Path,
    at: u64,
    free: BTreeMap<u64, u64>,
    limits: Limits,
) -> io::Result<Snapshot> {
    record_with(state, at, free, limits, false, |_| Ok(()))
}

/// Persist admission and transition evidence together, then acknowledge queued events.
pub fn record_with(
    state: &Path,
    at: u64,
    free: BTreeMap<u64, u64>,
    limits: Limits,
    complete: bool,
    publish: impl FnOnce(&Snapshot) -> io::Result<()>,
) -> io::Result<Snapshot> {
    record_io::ensure_private_dir(state)?;
    let _lease = lockfile::try_lock(&state.join("disk-build-pressure.lock"))
        .map_err(io::Error::other)?
        .ok_or_else(|| io::Error::other("disk pressure sampler already running"))?;
    let mut snapshot = read(state)?;
    // A complete sample can retire devices renumbered on remount or replaced in configuration.
    if complete {
        snapshot
            .devices
            .retain(|device, _| free.contains_key(device));
    }
    for (device, free_bytes) in free {
        let previous = snapshot.devices.get(&device).copied();
        let held = previous.and_then(|sample| sample.held_since);
        let projected = previous.is_some_and(|sample| {
            let gap = at.saturating_sub(sample.at);
            let lost = sample.free.saturating_sub(free_bytes);
            gap > 0
                && gap <= MAX_SAMPLE_GAP_S
                && lost > 0
                && u128::from(lost) * HORIZON_S
                    >= u128::from(free_bytes.saturating_sub(limits.floor)) * u128::from(gap)
        });
        let hold = free_bytes <= limits.hold
            || projected
            || (held.is_some() && free_bytes < limits.resume);
        let alarm = free_bytes <= limits.floor;
        if hold != held.is_some() {
            snapshot.events.push(Event {
                device,
                status: if hold { Status::Hold } else { Status::Resume },
                free_bytes,
                observed_at: at,
            });
        }
        if alarm && previous.is_none_or(|sample| !sample.alarm) {
            snapshot.events.push(Event {
                device,
                status: Status::Alarm,
                free_bytes,
                observed_at: at,
            });
        }
        snapshot.devices.insert(
            device,
            Device {
                at,
                free: free_bytes,
                held_since: hold.then(|| held.unwrap_or(at)),
                alarm,
            },
        );
    }
    // A delivery failure must still close admission and allow the cleanup request.
    let path = state.join(FILE);
    record_io::atomic_write_private(&path, &serde_json::to_vec(&snapshot)?)?;
    if !snapshot.events.is_empty() {
        match publish(&snapshot) {
            Ok(()) => {
                snapshot.events.clear();
                record_io::atomic_write_private(&path, &serde_json::to_vec(&snapshot)?)?;
            }
            Err(error) => eprintln!("ALERT disk pressure enqueue failed: {error}"),
        }
    }
    Ok(snapshot)
}

/// Reject new builds while a measured filesystem is held.
pub fn require_capacity(state: &Path) -> io::Result<()> {
    let snapshot = read(state).map_err(|error| {
        io::Error::other(format!("disk_low: cannot read build pressure: {error}"))
    })?;
    if let Some((device, sample)) = snapshot
        .devices
        .into_iter()
        .find(|(_, sample)| sample.held_since.is_some())
    {
        return Err(io::Error::other(format!(
            "disk_low: build hold on device {device}, {} bytes free",
            sample.free
        )));
    }
    Ok(())
}

/// Apply local pressure admission to build launches using the configured state directory.
pub(crate) fn admit() -> io::Result<()> {
    crate::cleanup_policy::site_state().map_or(Ok(()), |state| require_capacity(&state))
}
