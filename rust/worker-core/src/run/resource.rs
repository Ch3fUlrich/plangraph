//! Resource observations for the ordinary run monitor.
use super::{group::RunGroup, record::RunRecord};
use serde_json::json;

pub(super) const PEAK_RSS_MB: &str = "peak_rss_mb";
pub(super) const CPU_SECONDS: &str = "cpu_seconds";

#[derive(Clone, Copy, Default)]
pub(super) struct ResourceSample {
    pub rss_bytes: Option<u64>,
    pub cpu_ms: Option<u64>,
}

impl ResourceSample {
    pub fn observe(&mut self, sample: Self) {
        self.rss_bytes = self.rss_bytes.max(sample.rss_bytes);
        self.cpu_ms = self.cpu_ms.max(sample.cpu_ms);
    }
}

#[derive(Default)]
pub(super) struct Measurements(Option<ResourceSample>);

impl Measurements {
    pub fn add_attempt(&mut self, attempt: ResourceSample) {
        self.0 = Some(match self.0 {
            None => attempt,
            Some(run) => ResourceSample {
                rss_bytes: run.rss_bytes.zip(attempt.rss_bytes).map(|(a, b)| a.max(b)),
                cpu_ms: run
                    .cpu_ms
                    .zip(attempt.cpu_ms)
                    .and_then(|(a, b)| a.checked_add(b)),
            },
        });
    }

    pub fn write(&self, record: &mut RunRecord) {
        let usage = self.0.unwrap_or_default();
        // An unmeasured retry can invalidate a field that was present on an earlier attempt.
        if usage.rss_bytes.is_some() || record.get(PEAK_RSS_MB).is_some() {
            record.set(
                PEAK_RSS_MB,
                json!(usage.rss_bytes.map(|rss| rss.div_ceil(1024 * 1024))),
            );
        }
        if usage.cpu_ms.is_some() || record.get(CPU_SECONDS).is_some() {
            record.set(
                CPU_SECONDS,
                json!(usage.cpu_ms.map(|ms| ms as f64 / 1000.0)),
            );
        }
    }
}

#[cfg(target_os = "linux")]
pub(super) fn probe(group: &dyn RunGroup) -> impl FnMut() -> ResourceSample + '_ {
    linux_probe(group, std::path::Path::new("/proc"))
}

#[cfg(not(target_os = "linux"))]
pub(super) fn probe(_group: &dyn RunGroup) -> impl FnMut() -> ResourceSample {
    ResourceSample::default
}

#[cfg(target_os = "linux")]
pub(super) fn linux_probe<'a>(
    group: &'a dyn RunGroup,
    proc_root: &'a std::path::Path,
) -> impl FnMut() -> ResourceSample + 'a {
    use super::group_unix::proc_start_time;
    use crate::cpu_linux::{cgroup_total_ms, LinuxSource};

    let identity = group.identity();
    let scope_cpu = identity
        .group
        .as_ref()
        .map(|group| std::path::Path::new(group).join("cpu.stat"));
    let mut plain_cpu = if scope_cpu.is_none() {
        LinuxSource::new(proc_root.into(), None, identity.pid).ok()
    } else {
        None
    };
    // SAFETY: sysconf takes only a selector and returns the native page size.
    let page_bytes = u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) })
        .ok()
        .filter(|page| *page > 0);
    move || {
        // An unscoped group is identified by its original leader, so do not
        // collect from a reused group ID after that leader has been reaped.
        if scope_cpu.is_none()
            && (identity.start_time.is_none()
                || proc_start_time(proc_root, identity.pid) != identity.start_time)
        {
            return ResourceSample::default();
        }
        let cpu_ms = match &scope_cpu {
            Some(path) => cgroup_total_ms(path).ok(),
            None => plain_cpu
                .as_mut()
                .and_then(|source| source.read().ok())
                .map(|sample| sample.total_ms),
        };
        ResourceSample {
            rss_bytes: page_bytes.and_then(|page_bytes| rss_bytes(group, proc_root, page_bytes)),
            cpu_ms,
        }
    }
}

#[cfg(target_os = "linux")]
fn rss_bytes(group: &dyn RunGroup, proc_root: &std::path::Path, page_bytes: u64) -> Option<u64> {
    use super::group_unix::proc_start_time;
    let members = group.members().ok()?;
    if members.is_empty() {
        return None;
    }
    let pages = members.iter().copied().try_fold(0u64, |total, pid| {
        let start = proc_start_time(proc_root, pid)?;
        let contents =
            std::fs::read_to_string(proc_root.join(pid.to_string()).join("statm")).ok()?;
        let resident = contents.split_whitespace().nth(1)?.parse().ok()?;
        // Keep a process that exits or is reused during a sample out of the estimate.
        if proc_start_time(proc_root, pid) != Some(start) {
            return None;
        }
        total.checked_add(resident)
    })?;
    // A cgroup member can exit between the membership scan and opening statm.
    // Recheck that the sample still belongs to the same membership.
    if group.members().ok()? != members {
        return None;
    }
    pages.checked_mul(page_bytes)
}
