//! Read-only rollout health probes.
use pg_worker_core::{host_command, redact};
use std::{
    collections::BTreeSet,
    ffi::OsStr,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, SystemTime},
};

/// Retry one failed probe after a short pause, returning only the second failure.
pub(super) fn retry<T>(
    step: &str,
    mut probe: impl FnMut() -> Result<T, String>,
) -> Result<T, String> {
    probe().or_else(|error| {
        eprintln!("RETRY host-sync {step}: {}", redact::redact(&error));
        std::thread::sleep(Duration::from_secs(1));
        probe()
    })
}

/// Run one bounded command on the candidate checkout and surface its sanitized failure.
pub(super) fn command(repo: &Path, program: &OsStr, args: &[&str]) -> Result<String, String> {
    capture(repo, Command::new(program).args(args))
}

/// Run a fully configured health command within the rollout probe budget.
fn capture(repo: &Path, command: &mut Command) -> Result<String, String> {
    let program = command.get_program().to_string_lossy().into_owned();
    let output = host_command::capture(
        command.current_dir(repo).stdin(Stdio::null()),
        Duration::from_secs(30),
    )
    .map_err(|error| format!("{program}: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "{program} exited {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Exercise each installed executable at its harmless CLI entry point.
pub(super) fn binary_health(repo: &Path, bin: &Path, names: &[String]) -> Result<(), String> {
    let isolated = retry("binary-health setup", || {
        tempfile::tempdir().map_err(|e| e.to_string())
    })?;
    for name in names {
        retry("binary-health", || {
            binary_probe(repo, &bin.join(name), isolated.path(), name)
        })?;
    }
    Ok(())
}

/// Invoke one installed binary using its read-only entry point.
fn binary_probe(repo: &Path, exe: &Path, isolated: &Path, name: &str) -> Result<(), String> {
    let probe = name.strip_suffix(".exe").unwrap_or(name);
    let (args, usage_exit) = match probe {
        "pg-spawnd" => {
            command(repo, exe.as_os_str(), &["health", "probe", "--json"])?;
            return Ok(());
        }
        "pg-disk-hygiene" | "pg-worktree-sweep" | "flow-watchdog" | "pg-process-cwds" => {
            (&["--help"][..], 1)
        }
        "pg-keeper-backup" => (&["--help"][..], 2),
        "pg-ctx" | "turn-budget-hook" => (&["--help"][..], 0),
        _ => (&["--version"][..], 0),
    };
    let output = host_command::capture(
        Command::new(exe)
            .args(args)
            .stdin(Stdio::null())
            .current_dir(isolated)
            .env_clear()
            .env("HOME", isolated)
            .env("USERPROFILE", isolated),
        Duration::from_secs(30),
    )
    .map_err(|e| format!("{name}: {e}"))?;
    if !output.status.success() && output.status.code() != Some(usage_exit) {
        return Err(format!(
            "{name} exited {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}

/// Dispatch a configured read-only health probe without a shell.
pub(super) fn health(repo: &Path, argv: &[String]) -> Result<(), String> {
    let args = argv[1..].iter().map(String::as_str).collect::<Vec<_>>();
    command(repo, OsStr::new(&argv[0]), &args).map(|_| ())
}

/// Plan a research seat with the configured spawner's own routing and harness admission.
/// The route stops before launch preparation needs a Cargo target.
pub(super) fn research_route(argv: &[String]) -> Option<Vec<String>> {
    let verb = argv.iter().skip(1).position(|arg| arg == "spawn")? + 1;
    let mut route = argv[..verb].to_vec();
    route.extend(["route", "--role", "research", "--json", "--card"].map(str::to_owned));
    // The spawner requires a positive estimate. A route check sends no model request.
    route.push(
        serde_json::json!({"task": "Verify host rollout research routing", "estimate_tokens": 1})
            .to_string(),
    );
    Some(route)
}

/// Require an eligible local research route, or execute a site-supplied probe wrapper.
pub(super) fn spawn_health(repo: &Path, argv: &[String]) -> Result<(), String> {
    let Some(route) = research_route(argv) else {
        return health(repo, argv);
    };
    let output = capture(
        repo,
        Command::new(&route[0])
            .args(&route[1..])
            .env("PLANGRAPH_OWN_HARNESS", "on"),
    )?;
    let plan: serde_json::Value = serde_json::from_str(&output)
        .map_err(|error| format!("invalid research route: {error}"))?;
    if plan["first_leg"]["id"].as_str().is_none_or(str::is_empty)
        || plan["first_leg"]["harness"]
            .as_str()
            .is_none_or(str::is_empty)
    {
        return Err("no eligible research leg on this host".into());
    }
    Ok(())
}

pub(super) struct UnitBaseline {
    pub(super) failed: BTreeSet<String>,
    cutoff: String,
}

impl UnitBaseline {
    /// Capture failed units and the journal cutoff before the release changes anything.
    pub(super) fn capture(repo: &Path) -> Result<Self, String> {
        let failed = failed_units(repo)?;
        let time = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_err(|error| error.to_string())?;
        let cutoff = format!("--until=@{}.{:06}", time.as_secs(), time.subsec_micros());
        Ok(Self { failed, cutoff })
    }

    /// Confirm apparent new failures against results recorded before the install.
    pub(super) fn newly_failed(
        &self,
        repo: &Path,
        excluded: &[String],
    ) -> Result<Vec<String>, String> {
        let failed = failed_units(repo)?;
        let mut newly_failed = Vec::new();
        for unit in failed.difference(&self.failed) {
            if !excluded.contains(unit) && !last_result_failed(repo, unit, &self.cutoff)? {
                newly_failed.push(unit.clone());
            }
        }
        Ok(newly_failed)
    }
}

/// Read the latest completion from the user manager, even if the unit started again.
fn last_result_failed(repo: &Path, unit: &str, cutoff: &str) -> Result<bool, String> {
    const UNIT_FAILED: &str = "be02cf6855d2428ba40df7e9d022f03d";
    const UNIT_SUCCEEDED: &str = "7ad2d189f7e94e70a38c781354912448";
    let result = command(
        repo,
        OsStr::new("journalctl"),
        &[
            "--user",
            "--quiet",
            "--no-pager",
            "--lines=1",
            "--output=json",
            "--output-fields=MESSAGE_ID",
            cutoff,
            "_COMM=systemd",
            &format!("USER_UNIT={unit}"),
            &format!("MESSAGE_ID={UNIT_FAILED}"),
            &format!("MESSAGE_ID={UNIT_SUCCEEDED}"),
        ],
    )?;
    if result.trim().is_empty() {
        return Ok(false);
    }
    let entry: serde_json::Value = serde_json::from_str(&result)
        .map_err(|error| format!("invalid completion record for {unit}: {error}"))?;
    Ok(entry["MESSAGE_ID"] == UNIT_FAILED)
}

/// Capture failed unit names without systemd's optional status glyph.
fn failed_units(repo: &Path) -> Result<BTreeSet<String>, String> {
    let result = command(
        repo,
        OsStr::new("systemctl"),
        &[
            "--user",
            "list-units",
            "--state=failed",
            "--plain",
            "--full",
            "--no-legend",
            "--no-pager",
        ],
    )?;
    Ok(result
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let unit = match fields.next()? {
                "●" | "×" => fields.next()?,
                unit => unit,
            };
            Some(unit.to_owned())
        })
        .collect())
}
