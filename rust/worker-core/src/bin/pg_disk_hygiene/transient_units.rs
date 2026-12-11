//! Reset only failed, stale transient units owned by plangraph.
use pg_worker_core::{disk_hygiene::Report, host_command};
use std::{
    io,
    process::Command,
    time::{Duration, Instant},
};

const DAY_MICROS: u64 = 24 * 60 * 60 * 1_000_000;

/// Read the clock used by systemd's StateChangeTimestampMonotonic property.
fn monotonic_micros() -> io::Result<u64> {
    let mut value = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: value is writable for the duration of the call.
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut value) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(value.tv_sec as u64 * 1_000_000 + value.tv_nsec as u64 / 1_000)
}

/// Run the bounded user-manager cleanup during an apply pass.
pub(super) fn cleanup(report: &mut Report, end: Instant) {
    if report.dry_run || report.error.is_some() {
        return;
    }
    let result = monotonic_micros().and_then(|now| {
        reset_stale(
            |args| {
                let mut command = Command::new("systemctl");
                command.args(["--user", "--no-pager"]).args(args);
                let bytes =
                    host_command::output_before(&mut command, Duration::from_secs(2), Some(end))?;
                String::from_utf8(bytes).map_err(io::Error::other)
            },
            now,
            &mut report.actions,
        )
    });
    if let Err(error) = result {
        report
            .skipped
            .push(format!("failed transient unit cleanup: {error}"));
    }
}

/// Match the generated run and watcher names reserved for transient units.
fn product_unit(unit: &str) -> bool {
    [("pg-run-", ".scope", 32), ("pg-watcher-", ".service", 16)]
        .into_iter()
        .any(|(prefix, suffix, size)| {
            unit.strip_prefix(prefix)
                .and_then(|id| id.strip_suffix(suffix))
                .is_some_and(|id| id.len() == size && id.bytes().all(|b| b.is_ascii_hexdigit()))
        })
}

/// Check identity, state and age again just before requesting a reset.
fn stale(unit: &str, properties: &str, now_micros: u64) -> bool {
    let properties = properties
        .lines()
        .filter_map(|line| line.split_once('='))
        .collect::<std::collections::BTreeMap<_, _>>();
    properties.get("Id") == Some(&unit)
        && properties.get("Transient") == Some(&"yes")
        && properties.get("ActiveState") == Some(&"failed")
        && properties
            .get("StateChangeTimestampMonotonic")
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|time| *time != 0)
            .and_then(|time| now_micros.checked_sub(time))
            .is_some_and(|age| age > DAY_MICROS)
}

/// Inspect the user manager and record the resets it confirms.
fn reset_stale(
    mut run: impl FnMut(&[&str]) -> io::Result<String>,
    now_micros: u64,
    actions: &mut Vec<String>,
) -> io::Result<()> {
    let units = run(&[
        "list-units",
        "--state=failed",
        "--plain",
        "--no-legend",
        "--full",
        "pg-run-*.scope",
        "pg-watcher-*.service",
    ])?;
    for unit in units
        .lines()
        .filter_map(|line| line.split_whitespace().next())
    {
        if !product_unit(unit) {
            continue;
        }
        let properties = run(&[
            "show",
            "--property=Id,Transient,ActiveState,StateChangeTimestampMonotonic",
            unit,
        ])?;
        if stale(unit, &properties, now_micros) {
            run(&["reset-failed", unit])?;
            actions.push(format!("reset failed transient systemd unit {unit}"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verify the sweep acts only on stale failed units with matching identity and ownership.
    #[test]
    fn resets_only_stale_failed_product_transients() {
        let owned = "pg-run-00000000000000000000000000000001.scope";
        let recent = "pg-run-00000000000000000000000000000002.scope";
        let persistent = "pg-run-00000000000000000000000000000003.scope";
        let changed = "pg-run-00000000000000000000000000000004.scope";
        let named = "pg-disk-hygiene.service";
        let another_tool = "run-u100.scope";
        let now = 90_000_000_000;
        let mut actions = Vec::new();
        let mut reset = Vec::new();
        reset_stale(
            |args| match args[0] {
                "list-units" => Ok([owned, recent, persistent, changed, named, another_tool]
                    .iter()
                    .map(|name| format!("{name} loaded failed failed description\n"))
                    .collect()),
                "show" => {
                    let unit = args.last().unwrap();
                    let (transient, state, time) = match *unit {
                        name if name == owned => ("yes", "failed", 1),
                        name if name == recent => ("yes", "failed", now - 10),
                        name if name == persistent => ("no", "failed", 1),
                        name if name == changed => ("yes", "active", 1),
                        _ => panic!("unowned unit inspected: {unit}"),
                    };
                    Ok(format!("Id={unit}\nTransient={transient}\nActiveState={state}\nStateChangeTimestampMonotonic={time}\n"))
                }
                "reset-failed" => {
                    reset.push(args[1].to_owned());
                    Ok(String::new())
                }
                _ => panic!("unexpected systemctl arguments: {args:?}"),
            },
            now,
            &mut actions,
        )
        .unwrap();
        assert_eq!(reset, [owned]);
        assert_eq!(
            actions,
            [format!("reset failed transient systemd unit {owned}")]
        );
    }
}
