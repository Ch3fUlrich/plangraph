//! Build resources shared by commands using a Cargo target pool.
use super::try_pool_slots;
use crate::cargo_cache::try_exclusive_lease;
use std::{ffi::OsStr, io, path::Path, process::Command};

/// The effective CPU count of this process, including the host's affinity restrictions.
pub fn host_cores() -> usize {
    std::thread::available_parallelism().map_or(1, |count| count.get())
}

/// Give a build its share of cores under the current leases, including shared use of
/// the primary. Take the sample at spawn time so newly acquired slots affect later commands.
pub fn configure_build_command(
    command: &mut Command,
    primary: &Path,
    cores: usize,
    job_limit: Option<usize>,
) -> io::Result<()> {
    let mut busy = 0;
    for slot in try_pool_slots(primary)? {
        if try_exclusive_lease(&slot)?.is_none() {
            busy += 1;
        }
    }
    let share = cores / busy.max(1);
    let jobs = job_limit.map_or(share, |limit| share.min(limit)).max(2);
    for key in ["CARGO_BUILD_JOBS", "RUST_TEST_THREADS"] {
        let configured = command
            .get_envs()
            .find(|(name, _)| *name == OsStr::new(key))
            .map_or_else(
                || std::env::var_os(key).is_some(),
                |(_, value)| value.is_some(),
            );
        if !configured {
            command.env(key, jobs.to_string());
        }
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: the child only changes its own priority using async-signal-safe libc calls.
        unsafe {
            command.pre_exec(|| {
                let priority = libc::getpriority(libc::PRIO_PROCESS, 0).max(10);
                if libc::setpriority(libc::PRIO_PROCESS, 0, priority) == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    Ok(())
}
