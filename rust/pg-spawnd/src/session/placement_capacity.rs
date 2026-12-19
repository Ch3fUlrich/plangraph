use super::{meminfo, read_text, run_probe, shell_quote, Host, Placement};
use pg_worker_core::host_probe::{self, CpuHeadroom};
use std::{path::Path, process::Command};

const WINDOWS_FREE: &str = "(Get-CimInstance Win32_OperatingSystem).FreePhysicalMemory";
const CAPACITY: &str = "cat /proc/meminfo && { if cores=$(nproc) && loads=$(cat /proc/loadavg); then printf 'pg-cpu: %s %s\\n' \"$cores\" \"$loads\"; fi; cat /proc/pressure/cpu 2>/dev/null || true; }";

impl Placement {
    /// Read RAM, CPU, and checkout disk together from the destination's launch environment.
    pub(super) fn capacity(
        &self,
        host: &Host,
        cwd: &Path,
        compare: bool,
    ) -> Option<(u64, Option<CpuHeadroom>, Option<u64>)> {
        let local = self.local(host);
        let windows = if host.0["memory_source"] == "windows" && (!local || compare) {
            let mut command = if local {
                let mut command = Command::new("powershell.exe");
                command.env_remove("FLEET_FORWARDED");
                command.args(["-NoProfile", "-Command", WINDOWS_FREE]);
                command
            } else {
                let mut command = host.ssh_command(5).ok()?;
                command.arg(format!("powershell -NoProfile -Command \"{WINDOWS_FREE}\""));
                command
            };
            let output = run_probe(&mut command, 10)?.replace('\0', "");
            Some(output.trim().parse::<u64>().ok()? / 1024)
        } else {
            None
        };
        let (info, cpu, disk) = if local {
            let cpu = host_probe::probe(host.name()).ok().and_then(|sample| {
                CpuHeadroom::new(sample.load1, sample.cpus as u64, sample.psi_cpu_avg10)
            });
            let disk = pg_worker_core::disk_runtime::disk_usage(cwd)
                .ok()
                .map(|free| free / (1 << 20));
            (read_text(Path::new("/proc/meminfo")).ok()?, cpu, disk)
        } else {
            let probe = format!(
                "{CAPACITY} && (LC_ALL=C df -Pk -- {} || true)",
                shell_quote(cwd.to_str()?)
            );
            let mut command = if host.0["shell"] == "bash" {
                host.bash(&probe).ok()?
            } else {
                let mut command = host.ssh_command(3).ok()?;
                command.arg(probe);
                command
            };
            let info = run_probe(&mut command, 5)?;
            let cpu = info
                .lines()
                .find_map(|line| line.strip_prefix("pg-cpu: "))
                .and_then(|line| {
                    let mut fields = line.split_whitespace();
                    let cores = fields.next()?.parse().ok()?;
                    let load = fields.next()?.parse().ok();
                    CpuHeadroom::new(load, cores, host_probe::parse_pressure(&info, "avg10"))
                });
            let disk = info
                .lines()
                .skip_while(|line| !line.starts_with("Filesystem"))
                .nth(1)
                .and_then(|line| line.split_whitespace().nth(3))
                .and_then(|free| free.parse::<u64>().ok())
                .map(|kb| kb / 1024);
            (info, cpu, disk)
        };
        let memory = meminfo(&info)?;
        Some((
            windows.map_or(memory, |windows| memory.min(windows)),
            cpu,
            disk,
        ))
    }
}
