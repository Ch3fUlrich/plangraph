use super::deadline::check_work;
use super::runtime::Options;
use super::{windows_ram, writer_limit, Env, HostFacts, Policy};
use pg_worker_core::host_probe;
use std::io::Read;
use std::path::Path;

/// What a live sample says about CPU, beside the host facts: the effective cpu count, the
/// one-minute load when the host reports one, and whether the kernel keeps a CPU pressure
/// (PSI) file, which then owns CPU saturation instead of load1.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Cpu {
    pub cpus: usize,
    pub load1: Option<f64>,
    pub psi: bool,
}

/// Only a missing `pressure/cpu` means "no PSI": a present file that is malformed, or that
/// cannot be opened (permission denied, a non-directory parent), still belongs to a PSI
/// kernel, so load must not pace in its place.
fn psi_present<T>(opened: &std::io::Result<T>) -> bool {
    !matches!(opened, Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}
/// Opens a file for the PSI check; tests replace it to inject an open error.
pub(super) type OpenPsi = fn(&Path) -> std::io::Result<std::fs::File>;
pub(super) fn open_psi(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::File::open(path)
}

#[derive(Clone, Copy)]
pub(super) struct Measured {
    pub cpu: Cpu,
    pub wsl_free_ram_bytes: u64,
    pub windows: Option<windows_ram::WindowsRam>,
}

/// Percent of the last five minutes during which at least one task waited for CPU.
fn parse_cpu_pressure(text: &str) -> Option<f64> {
    text.lines()
        .find_map(|line| line.strip_prefix("some "))?
        .split_whitespace()
        .find_map(|field| field.strip_prefix("avg300="))?
        .parse()
        .ok()
        .filter(|pressure| (0.0..=100.0).contains(pressure))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn sample(
    host: &str,
    disk_root: &Path,
    env: &Env,
    options: &Options,
    policy: &Policy,
    state: &Path,
    now: i64,
) -> Result<(HostFacts, Measured, Option<String>), String> {
    let proc_root = &options.proc;
    let cpus = (options.cpu_count)().map_err(|e| format!("capacity probe: {e}"))?;
    let ts_ms = u64::try_from(now)
        .map_err(|_| "capacity probe: invalid tick time")?
        .saturating_mul(1000);
    let metrics = host_probe::probe_load_optional_at(host, proc_root, cpus, ts_ms)
        .map_err(|e| format!("capacity probe: {e}"))?;
    let disk =
        |path: &Path| (options.disk_usage)(path).map_err(|e| format!("capacity disk probe: {e}"));
    let mut free_disk_bytes = disk(disk_root)?;
    if let Some(target) = env
        .get("CARGO_TARGET_DIR")
        .map(Path::new)
        .filter(|p| p.exists())
    {
        free_disk_bytes = free_disk_bytes.min(disk(target)?);
    }
    let observed_at = now;
    let wsl_free_ram_bytes = metrics.mem_available_mb.saturating_mul(1024 * 1024);
    let version = std::fs::read_to_string(proc_root.join("version")).unwrap_or_default();
    let mut windows_error = None;
    let windows = if windows_ram::is_wsl(&version, env.get("WSL_INTEROP").map(String::as_str)) {
        check_work()?;
        let live =
            windows_ram::read_powershell(env).inspect_err(|why| windows_error = Some(why.clone()));
        check_work()?;
        let cached = windows_ram::read_with_cache(
            || live,
            state,
            observed_at,
            policy.facts_max_age_seconds,
            options.dry,
        );
        if options.readback {
            cached.ok()
        } else {
            Some(cached?)
        }
    } else {
        None
    };
    let psi = (options.open_psi)(&proc_root.join("pressure/cpu"));
    let has_psi = psi_present(&psi);
    let cpu_pressure_avg300 = psi.ok().and_then(|mut file| {
        let mut text = String::new();
        file.read_to_string(&mut text).ok()?;
        parse_cpu_pressure(&text)
    });
    let facts = HostFacts {
        host: host.to_owned(),
        free_ram_bytes: windows_ram::effective_free(
            if windows_error.is_some() && windows.is_none() {
                0
            } else {
                wsl_free_ram_bytes
            },
            windows,
            policy.windows_ram_floor_bytes,
        ),
        free_disk_bytes,
        quota_remaining_percent: None,
        cpu_pressure_avg300,
        observed_at,
        running_writers: 0,
        kill_switch: false,
        now: 0,
        fleet: Default::default(),
    };
    let cpu = Cpu {
        cpus: metrics.cpus,
        load1: metrics.load1,
        psi: has_psi,
    };
    Ok((
        facts,
        Measured {
            cpu,
            wsl_free_ram_bytes,
            windows,
        },
        windows_error,
    ))
}

/// The writer budget of one live sample: the slots free RAM allows, the pacing that load adds,
/// and the numbers behind both, so the decision line shows why a host admits or refuses.
/// `limit` is `None` for a host the policy does not list: it has RAM slots but no writers.
#[derive(Debug, PartialEq)]
pub(super) struct Budget {
    pub slots_by_ram: usize,
    pub new_writers_allowed: usize,
    pub load_paced: bool,
    pub limit: Option<usize>,
}

/// Hosts admit by free RAM (D-5122): new writer slots = (free RAM - floor) / RAM per writer.
/// Load never refuses; a host without a PSI file whose load1 is at or above its cpu count
/// only starts one new writer per tick, so builds already running get room first.
/// The limit of a listed host is written into `policy`; an unlisted host gets none.
pub(super) fn apply(
    facts: &mut HostFacts,
    policy: &mut Policy,
    cpu: Cpu,
) -> Result<Budget, String> {
    if facts.host.is_empty()
        || cpu.cpus == 0
        || cpu
            .load1
            .is_some_and(|load| !load.is_finite() || load < 0.0)
    {
        return Err("invalid live host capacity".into());
    }
    facts.free_ram_bytes = facts.free_ram_bytes.saturating_sub(policy.ram_floor_bytes);
    let slots_by_ram = usize::try_from(
        facts
            .free_ram_bytes
            .checked_div(policy.ram_per_run_bytes)
            .unwrap_or(0),
    )
    .unwrap_or(usize::MAX);
    let load_paced = !cpu.psi && cpu.load1.is_some_and(|load| load >= cpu.cpus as f64);
    let listed = writer_limit(&facts.host, policy).is_some();
    let new_writers_allowed = match (listed, load_paced) {
        (false, _) => 0,
        (true, true) => slots_by_ram.min(1),
        (true, false) => slots_by_ram,
    };
    let limit = listed.then(|| facts.running_writers.saturating_add(new_writers_allowed));
    if let Some(limit) = limit {
        policy.max_writers.insert(facts.host.clone(), limit);
    }
    Ok(Budget {
        slots_by_ram,
        new_writers_allowed,
        load_paced,
        limit,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Error, ErrorKind};

    #[test]
    fn only_a_missing_pressure_file_means_no_psi() {
        assert!(!psi_present::<()>(&Err(ErrorKind::NotFound.into())));
        for kind in [
            ErrorKind::PermissionDenied,
            ErrorKind::InvalidData,
            ErrorKind::NotADirectory,
            ErrorKind::Other,
        ] {
            assert!(psi_present::<()>(&Err(Error::from(kind))), "{kind:?}");
        }
        assert!(psi_present(&Ok(())));
    }

    #[test]
    fn psi_text_gives_some_avg300_and_other_text_gives_none() {
        let text =
            "some avg10=63.12 avg60=65.26 avg300=70.15 total=21880727490\nfull avg300=0.00\n";
        assert_eq!(parse_cpu_pressure(text), Some(70.15));
        for bad in [
            "",
            "full avg300=3.0",
            "some avg10=1.0",
            "some avg300=NaN",
            "some avg300=101",
        ] {
            assert_eq!(parse_cpu_pressure(bad), None);
        }
    }
}
