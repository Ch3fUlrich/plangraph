//! Build resources shared by commands using a Cargo target pool.
use super::try_pool_slots;
use crate::cargo_cache::try_exclusive_lease;
use std::{io, path::Path, process::Command};

/// The effective CPU count of this process, including the host's affinity restrictions.
pub fn host_cores() -> usize {
    std::thread::available_parallelism().map_or(1, |count| count.get())
}

/// Give a build its share of cores under the current leases, including shared use of
/// the primary. Take the sample at spawn time so newly acquired slots affect later commands.
/// Builds running now on the pool of `primary`: its slots and run targets under an exclusive lease.
pub fn busy_slots(primary: &Path) -> io::Result<usize> {
    let mut busy = 0;
    for slot in try_pool_slots(primary)? {
        if try_exclusive_lease(&slot)?.is_none() {
            busy += 1;
        }
    }
    for run in crate::cargo_run_target::run_targets(primary) {
        if try_exclusive_lease(&run)?.is_none() {
            busy += 1;
        }
    }
    Ok(busy)
}

pub fn configure_build_command(
    command: &mut Command,
    primary: &Path,
    cores: usize,
    job_limit: Option<usize>,
) -> io::Result<()> {
    let busy = busy_slots(primary)?;
    let settings = crate::rust_build::RustBuild::current();
    let mut jobs = settings.jobs(cores, busy);
    if let Some(limit) = job_limit {
        jobs = jobs.min(limit).max(1);
    }
    settings.apply(command, jobs);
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
