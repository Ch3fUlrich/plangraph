//! Project the host profile into the environment of each local worker unit.
use pg_worker_core::{host_profile::HostProfile, run::record_io::atomic_write_private};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

const UNITS: [&str; 3] = [
    "pg-spawnd-serve.service",
    "pg-feeder.service",
    "pg-disk-hygiene.service",
];
const ENV_FILE: &str = ".config/plangraph/host-profile.env";
const START: &str = "# BEGIN plangraph host profile";
const END: &str = "# END plangraph host profile";

/// Store the drop-in in the same user unit directory as the release installer.
fn drop_in(home: &Path, unit: &str) -> PathBuf {
    pg_worker_core::host_projection::config_dir(home)
        .with_file_name("systemd")
        .join(format!("user/{unit}.d/90-plangraph-host-profile.conf"))
}

/// Environment entries are defaults. Systemd applies all EnvironmentFiles afterwards.
fn drop_in_contents(values: &BTreeMap<String, String>) -> String {
    let mut service = String::from("[Service]\n");
    for (key, value) in values {
        let escaped = value
            .replace('\\', r"\\")
            .replace('"', r#"\""#)
            .replace('%', "%%");
        service.push_str(&format!("Environment=\"{key}={escaped}\"\n"));
    }
    service
}

/// Read a missing optional configuration file as empty, preserving other IO errors.
fn read_optional(path: &Path) -> io::Result<String> {
    match fs::read_to_string(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        result => result,
    }
}

/// Every file mutated by applying a profile, including an interrupted rollout marker.
pub(crate) fn projection_paths(home: &Path) -> Vec<PathBuf> {
    let env = home.join(ENV_FILE);
    [
        home.join(".config/plangraph/plangraph.env"),
        env.with_extension("pending"),
        env,
    ]
    .into_iter()
    .chain(UNITS.map(|unit| drop_in(home, unit)))
    .collect()
}

/// Restore the environment of running units after their profile files are rolled back.
pub(crate) fn restore_projection() -> io::Result<()> {
    systemctl(&["daemon-reload"])?;
    for unit in UNITS {
        if main_pid(unit)?.is_some() {
            systemctl(&["try-restart", unit])?;
        }
    }
    Ok(())
}

/// Publish a file only when the contents changed.
fn write_changed(path: &Path, text: &str) -> io::Result<bool> {
    if read_optional(path)? == text && path.is_file() {
        return Ok(false);
    }
    atomic_write_private(path, text.as_bytes())?;
    Ok(true)
}

/// Replace the generated block while preserving the operator's other assignments.
fn projected_env(original: &str, generated: &str) -> io::Result<String> {
    let mut output = format!("{START}\n{generated}{END}\n");
    let mut inside = false;
    for line in original.split_inclusive('\n') {
        match (line.trim_end_matches(['\n', '\r']), inside) {
            (START, false) => inside = true,
            (END, true) => inside = false,
            (START | END, _) => {
                return Err(io::Error::other("invalid host profile environment block"))
            }
            (_, true) => {}
            (_, false) => output.push_str(line),
        }
    }
    if inside {
        return Err(io::Error::other(
            "unterminated host profile environment block",
        ));
    }
    Ok(output)
}

/// Run a bounded systemd user-manager operation.
fn systemctl(args: &[&str]) -> io::Result<Vec<u8>> {
    pg_worker_core::host_command::output(
        Command::new("systemctl").arg("--user").args(args),
        Duration::from_secs(45),
    )
}

/// Read the unit's current main process. Inactive timer services apply the new file on launch.
fn main_pid(unit: &str) -> io::Result<Option<u32>> {
    let bytes = systemctl(&["show", "--property=LoadState", "--property=MainPID", unit])?;
    let text = std::str::from_utf8(&bytes).map_err(io::Error::other)?;
    if text.lines().any(|line| line == "LoadState=not-found") {
        return Ok(None);
    }
    text.lines()
        .find_map(|line| line.strip_prefix("MainPID="))
        .and_then(|value| value.parse::<u32>().ok())
        .map(|pid| (pid != 0).then_some(pid))
        .ok_or_else(|| io::Error::other("systemd did not report a main process"))
}

/// Compare only profile-owned keys in the running process. Environment values stay private.
fn changed_keys(
    unit: &str,
    expected: &BTreeMap<String, String>,
    overridden: &std::collections::BTreeSet<String>,
) -> io::Result<Vec<String>> {
    let Some(pid) = main_pid(unit)? else {
        return Ok(Vec::new());
    };
    let bytes = match fs::read(format!("/proc/{pid}/environ")) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound && main_pid(unit)?.is_none() => {
            return Ok(Vec::new());
        }
        Err(error) => return Err(error),
    };
    let mut actual = BTreeMap::new();
    for entry in bytes.split(|&byte| byte == 0) {
        let Some(index) = entry.iter().position(|&byte| byte == b'=') else {
            continue;
        };
        actual.insert(&entry[..index], &entry[index + 1..]);
    }
    Ok(expected
        .iter()
        .filter(|(key, value)| {
            !overridden.contains(*key)
                && actual.get(key.as_bytes()).copied() != Some(value.as_bytes())
        })
        .map(|(key, _)| key.clone())
        .collect())
}

/// Exclude profile defaults overridden by the installed unit's operator environment files.
fn operator_keys(home: &Path, unit: &str) -> io::Result<std::collections::BTreeSet<String>> {
    let config = home.join(".config/plangraph");
    let base = projected_env(&read_optional(&config.join("plangraph.env"))?, "")?;
    let mut text = base;
    if unit == "pg-disk-hygiene.service" {
        for file in [
            "host-link.env",
            "disk-hygiene.env",
            "disk-hygiene-service.env",
        ] {
            text.push('\n');
            text.push_str(&read_optional(&config.join(file))?);
        }
    }
    Ok(text
        .lines()
        .filter(|line| !line.trim_start().starts_with(['#', ';']))
        .filter_map(|line| line.split_once('='))
        .map(|(key, _)| key.trim().to_owned())
        .collect())
}

/// Apply and read back the profile for the installed worker units.
fn apply(
    home: &Path,
    profile: &HostProfile,
    mut capture: impl FnMut(&[PathBuf]) -> io::Result<()>,
) -> io::Result<()> {
    let env_path = home.join(ENV_FILE);
    let lock_path = home.join(".config/plangraph/host-profile-apply");
    pg_worker_core::run::record_io::ensure_private_dir(lock_path.parent().unwrap())?;
    let _lock = pg_worker_core::lockfile::try_lock(&lock_path)
        .map_err(io::Error::other)?
        .ok_or_else(|| io::Error::other("another host profile rollout is active"))?;
    let free = crate::site::host_profile::free_gb(home);
    let expected = profile.env(&home.to_string_lossy(), 0, &free);
    let generated = HostProfile::render_env(&expected);
    let pending = env_path.with_extension("pending");
    let recovering = pending.try_exists()?;
    let base = home.join(".config/plangraph/plangraph.env");
    let projected = projected_env(&read_optional(&base)?, &generated)?;
    let drop_in_text = drop_in_contents(&expected);
    let checks: Vec<_> = UNITS
        .into_iter()
        .map(|unit| {
            let overrides = operator_keys(home, unit)?;
            changed_keys(unit, &expected, &overrides)
                .map(|keys| (unit, keys, overrides))
                .map_err(|error| io::Error::other(format!("{unit}: {error}")))
        })
        .collect::<io::Result<_>>()?;
    capture(&projection_paths(home))?;
    write_changed(&pending, "profile rollout pending\n")?;
    let mut updated = write_changed(&base, &projected)?;
    updated |= write_changed(&env_path, &generated)?;
    for unit in UNITS {
        updated |= write_changed(&drop_in(home, unit), &drop_in_text)?;
    }
    if updated || recovering || checks.iter().any(|(_, keys, _)| !keys.is_empty()) {
        systemctl(&["daemon-reload"])?;
    }
    for (unit, keys, overrides) in checks {
        if !keys.is_empty() || ((updated || recovering) && main_pid(unit)?.is_some()) {
            systemctl(&["try-restart", unit])?;
        }
        let remaining = changed_keys(unit, &expected, &overrides)?;
        if !remaining.is_empty() {
            return Err(io::Error::other(format!(
                "{unit}: effective environment drift for {}",
                remaining.join(", ")
            )));
        }
    }
    fs::remove_file(pending)
}

/// Find and apply the site profile for a host selected by the rollout configuration.
pub(crate) fn apply_for_host(
    repo: &Path,
    home: &Path,
    host: &str,
) -> io::Result<Option<Vec<String>>> {
    apply_for_host_with(repo, home, host, |_| Ok(()))
}

/// Apply the profile after offering its projection destinations to the release transaction.
fn apply_for_host_with(
    repo: &Path,
    home: &Path,
    host: &str,
    capture: impl FnMut(&[PathBuf]) -> io::Result<()>,
) -> io::Result<Option<Vec<String>>> {
    if !pg_worker_core::fleet_series::valid_host(host) {
        return Err(io::Error::other("invalid host profile id"));
    }
    let path = HostProfile::path_in(repo, host);
    if path.try_exists()? {
        let profile = HostProfile::load(&path).map_err(io::Error::other)?;
        if profile.host != host {
            return Err(io::Error::other(
                "host profile id does not match its filename",
            ));
        }
        apply(home, &profile, capture)?;
        let drift = profile.drift(&crate::site::host_profile::free_gb(home));
        return Ok(Some(drift.iter().map(ToString::to_string).collect()));
    }
    Ok(None)
}

/// Apply local profile changes every rollout cycle and report drift in the oversight inbox.
pub(crate) fn observe_rollout(repo: &Path, home: &Path, host: &str) {
    report(home, host, apply_for_host(repo, home, host));
}

/// Report profile drift even when the observation inbox is temporarily unavailable.
fn report(home: &Path, host: &str, result: io::Result<Option<Vec<String>>>) {
    let findings = result.unwrap_or_else(|error| Some(vec![error.to_string()]));
    if let Some(findings) = findings {
        for finding in &findings {
            eprintln!("DRIFT {finding}");
        }
        if let Err(error) = crate::oversight::host_profile_observation(home, host, findings) {
            eprintln!("DRIFT cannot record host profile observation: {error}");
        }
    }
}

/// Apply the local profile and include its projection in the release rollback journal.
pub(crate) fn observe_local_release(
    repo: &Path,
    home: &Path,
    mut capture: impl FnMut(&[PathBuf]) -> io::Result<()>,
) -> io::Result<()> {
    let path = pg_worker_core::host_projection::config_dir(home).join("hosts.json");
    if path.try_exists()? {
        let registry =
            pg_worker_core::hosts::HostRegistry::load(&path).map_err(io::Error::other)?;
        let host = &registry.self_host().id;
        let mut journal_error = None;
        let result = apply_for_host_with(repo, home, host, |paths| {
            capture(paths).inspect_err(|error| {
                journal_error = Some(error.to_string());
            })
        });
        if let Some(error) = journal_error {
            return Err(io::Error::other(error));
        }
        report(home, host, result);
    }
    Ok(())
}

/// Compare the staged files and active worker processes with the requested host profile.
pub(crate) fn drift(home: &Path, profile: &HostProfile) -> io::Result<Vec<String>> {
    let free = crate::site::host_profile::free_gb(home);
    let expected = profile.env(&home.to_string_lossy(), 0, &free);
    let generated = HostProfile::render_env(&expected);
    let env_path = home.join(ENV_FILE);
    let staged = read_optional(&env_path)?;
    let mut findings = Vec::new();
    if staged != generated || !env_path.is_file() {
        findings.push("generated host-profile.env differs from the profile".into());
    }
    let base = read_optional(&home.join(".config/plangraph/plangraph.env"))?;
    if projected_env(&base, &generated)? != base {
        findings.push("generated block in plangraph.env differs from the profile".into());
    }
    let drop_in_text = drop_in_contents(&expected);
    for unit in UNITS {
        if read_optional(&drop_in(home, unit))? != drop_in_text {
            findings.push(format!("{unit}: profile drop-in missing or changed"));
            continue;
        }
        match changed_keys(unit, &expected, &operator_keys(home, unit)?) {
            Ok(keys) if keys.is_empty() => {}
            Ok(keys) => findings.push(format!("{unit}: environment drift for {}", keys.join(", "))),
            Err(error) => findings.push(format!("{unit}: environment readback failed ({error})")),
        }
    }
    Ok(findings)
}

/// Install an explicit profile on the local worker.
pub(super) fn run(args: &[OsString]) -> i32 {
    let [profile] = args else {
        eprintln!("usage: host-sync --install-host-profile PROFILE");
        return 2;
    };
    let result = super::Env::from_process()
        .home
        .ok_or_else(|| io::Error::other("HOME is not set"))
        .and_then(|home| {
            let profile = HostProfile::load(Path::new(profile)).map_err(io::Error::other)?;
            apply(&home, &profile, |_| Ok(()))?;
            let drift = profile.drift(&crate::site::host_profile::free_gb(&home));
            for finding in &drift {
                eprintln!("DRIFT {finding}");
            }
            Ok(i32::from(!drift.is_empty()))
        });
    result.unwrap_or_else(|error| {
        eprintln!("FAIL host profile: {error}");
        1
    })
}

/// A locked or corrupt observation store cannot fence host profile processing.
#[test]
fn profile_report_does_not_propagate_a_broken_inbox() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let inbox = home.join(".local/state/plangraph/oversight/inbox/attended-impl/open/fixture.json");
    fs::create_dir_all(inbox.parent().unwrap()).unwrap();
    fs::write(&inbox, "{").unwrap();
    let findings = vec!["fixture drift".into()];
    assert!(crate::oversight::host_profile_observation(home, "fixture", findings.clone()).is_err());
    report(home, "fixture", Ok(Some(findings)));
    assert_eq!(fs::read_to_string(inbox).unwrap(), "{");
}
