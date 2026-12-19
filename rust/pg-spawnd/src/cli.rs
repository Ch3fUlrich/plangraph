//! Argument parsing and dispatch for the `pg-spawnd` CLI.

use pg_worker_core::host_probe::{HostProbe, HostProbeError};
use std::ffi::OsString;
use std::io::Write;

#[cfg(target_os = "linux")]
pub(crate) const USAGE: &str =
    "Usage: pg-spawnd <probe|place|ps|serve|shim|steps|check|batch-steps|head-gate|host|health|agents-view|ledger-report|writer|seat|review-parts|review-route|check-manage-key|check-install|resume|resume-local|writer-stop|writer-resume|writer-recover|steer-local|session|hand-run|settings-web|replay-b16> [args]";
#[cfg(not(target_os = "linux"))]
pub(crate) const USAGE: &str =
    "Usage: pg-spawnd <probe|place|ps|serve|shim|steps|check|head-gate|host|health|agents-view|ledger-report|writer|seat|review-parts|review-route|check-manage-key|check-install|worker-liveness|worker-maintenance|resume|writer-stop|writer-resume|writer-recover|steer-local|settings-web|replay-b16> [args]";

/// `--help`/`-h` print usage and exit 0 only as the CLI's first argument or a
/// verb's first argument; anywhere else they are unknown flags and fail. As a
/// flag value (e.g. `--host-id -h`) they are that value.
fn is_help(arg: &str) -> bool {
    arg == "--help" || arg == "-h"
}

fn parse_probe(
    args: std::vec::IntoIter<String>,
    out: &mut dyn Write,
    reader: impl FnOnce(&str) -> Result<HostProbe, HostProbeError>,
) -> Result<(), String> {
    let mut json = false;
    let mut host_id = None;
    let mut args = args;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--json" if !json => json = true,
            "--host-id" if host_id.is_none() => {
                let value = args.next().ok_or("missing or invalid --host-id")?;
                if value.starts_with('-') {
                    return Err("missing or invalid --host-id".into());
                }
                host_id = Some(value);
            }
            _ => return Err("unknown or duplicate flag".into()),
        }
    }
    let id = host_id
        .filter(|s| {
            (1..=32).contains(&s.len())
                && s.as_bytes()[0].is_ascii_lowercase()
                && s.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
        .ok_or("missing or invalid --host-id")?;
    if !json {
        return Err("missing --json".into());
    }
    let result = reader(&id).map_err(|e| e.to_string())?;
    writeln!(
        out,
        "{}",
        serde_json::to_string(&result).map_err(|e| e.to_string())?
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

fn parse_serve(args: std::vec::IntoIter<String>) -> Result<(), String> {
    let mut socket: Option<String> = None;
    let mut state: Option<String> = None;
    let mut options = crate::serve_options::Options::default();
    let mut seen = std::collections::HashSet::new();
    let mut args = args;
    while let Some(arg) = args.next() {
        if !seen.insert(arg.clone()) {
            return Err("unknown or duplicate flag".into());
        }
        match arg.as_str() {
            "--host-id" | "--max-runs" | "--max-queued" | "--placement" => {
                options.set(&arg, &args.next().ok_or("missing flag value")?)?;
            }
            "--no-scope" => options.no_scope = true,
            "--state" if state.is_none() => {
                state = Some(args.next().ok_or("missing or invalid --state")?);
            }
            "--socket" if socket.is_none() => {
                socket = Some(args.next().ok_or("missing or invalid --socket")?);
            }
            _ => return Err("unknown or duplicate flag".into()),
        }
    }
    let state = crate::state::resolve_state(state.as_deref(), |key| std::env::var_os(key))?;
    crate::serve::run(socket, state, options.resolve()?)
}

fn parse_shim(args: std::vec::IntoIter<String>) -> Result<(), String> {
    let mut socket: Option<String> = None;
    let mut args = args;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--socket" if socket.is_none() => {
                socket = Some(args.next().ok_or("missing or invalid --socket")?);
            }
            _ => return Err("unknown or duplicate flag".into()),
        }
    }
    crate::shim::run(socket)
}

/// Dispatch the Rust daemon commands and public run queries.
pub(crate) fn execute(
    args: Vec<OsString>,
    out: &mut dyn Write,
    reader: impl FnOnce(&str) -> Result<HostProbe, HostProbeError>,
) -> Result<(), String> {
    if args == ["--version"] {
        return writeln!(out, "pg-spawnd {}", env!("CARGO_PKG_VERSION"))
            .map_err(|error| error.to_string());
    }
    if matches!(
        crate::run_query_cli::command(&args),
        Some("wait" | "status" | "ps" | "result")
    ) {
        let code = crate::run_query_cli::execute(&args, out)?;
        out.flush().map_err(|error| error.to_string())?;
        if code != 0 {
            std::process::exit(code);
        }
        return Ok(());
    }
    let mut args = args
        .into_iter()
        .map(|arg| arg.into_string().map_err(|_| "non-UTF-8 argument"))
        .collect::<Result<Vec<_>, _>>()?
        .into_iter();
    let first = args.next();
    if first.as_deref() == Some("fleet-snapshot") && args.len() == 0 {
        return writeln!(out, "{}", crate::fleet_snapshot::run()?)
            .map_err(|_| "fleet output failed".into());
    }
    if first.as_deref() == Some("--child-start") && args.len() == 0 {
        return Ok(());
    }
    if first.as_deref() == Some("--child-writer-paths") {
        return crate::native_writer_sandbox::probe_write_paths(args.as_slice());
    }
    if first.as_deref() == Some("--child-check-writes") {
        return crate::native_writer_host::preflight::child_check_writes(args.as_slice());
    }
    if first.as_deref() == Some("native-tools") {
        let check_sandbox = match args.as_slice() {
            [] => false,
            [flag] if flag == "--check-sandbox" => true,
            _ => return Err("native-tools accepts only --check-sandbox".into()),
        };
        return writeln!(
            out,
            "{}",
            crate::native_writer_tools::snapshot(check_sandbox)?
        )
        .map_err(|e| e.to_string());
    }
    if first.as_deref() == Some("doctor-sources") && args.len() == 0 {
        return writeln!(
            out,
            "{}",
            serde_json::to_string(&crate::doctor_sources::run()).unwrap()
        )
        .map_err(|e| e.to_string());
    }
    if first.as_deref().is_some_and(is_help) {
        writeln!(out, "{USAGE}").map_err(|e| e.to_string())?;
        return Ok(());
    }
    let verb = first;
    let rest: Vec<String> = args.collect();
    #[cfg(target_os = "linux")]
    if verb.as_deref() == Some("mcp-helper-sweep") {
        return crate::mcp_helpers::execute(&rest, out);
    }
    if let Some(command @ ("writer" | "seat")) = verb.as_deref() {
        let code = crate::plan_start::run(command, &rest, out)?;
        out.flush().map_err(|e| e.to_string())?;
        if code != 0 {
            std::process::exit(code);
        }
        return Ok(());
    }

    if verb.as_deref() == Some("ci-slowest-snapshot") {
        return publish_slowest_snapshot(&rest, std::io::stdin().lock());
    }
    if verb.as_deref() == Some("head-gate") {
        let code = pg_spawnd::head_gate::execute(&rest, out)?;
        out.flush().map_err(|e| e.to_string())?;
        if code != 0 {
            std::process::exit(code);
        }
        return Ok(());
    }
    if verb.as_deref() == Some("place") {
        if rest == ["--overflow-json"] {
            return crate::overflow_placement::execute(std::io::stdin().lock(), out);
        }
        if rest == ["--overflow-compare"] {
            return crate::overflow_placement::compare(std::io::stdin().lock(), out);
        }
        if rest == ["--overflow-queue"] {
            return crate::overflow_placement::local_queue(std::io::stdin().lock(), out);
        }
        return crate::place::execute(&rest, out);
    }
    #[cfg(target_os = "linux")]
    if verb.as_deref() == Some("hand-run") {
        let code = crate::hand_run::execute(&rest)?;
        if code != 0 {
            std::process::exit(code);
        }
        return Ok(());
    }
    if verb.as_deref() == Some("host") {
        return crate::host_tools::execute(&rest, out);
    }
    if verb.as_deref() == Some("render-review-order") {
        return crate::review_order_catalog::execute(&rest, out);
    }
    if let Some(name @ ("project-spawn-attempt" | "validate-attempt-route")) = verb.as_deref() {
        return crate::attempt_outcome::execute(name, rest, out);
    }
    if let Some(name @ ("attempt-coverage-input" | "attempt-coverage")) = verb.as_deref() {
        return crate::attempt_coverage::execute(name, &rest, out);
    }
    #[cfg(target_os = "linux")]
    if verb.as_deref() == Some("batch-steps") {
        return crate::native_writer_host::execute_batch_steps(&rest, out);
    }
    if verb.as_deref() == Some("check") {
        // The card arrives on stdin; the exit code is the check's, not a usage error's.
        let code = pg_worker_core::check_role::execute(&rest, std::io::stdin(), out)?;
        if code != 0 {
            let _ = out.flush();
            std::process::exit(code);
        }
        return Ok(());
    }
    if verb.as_deref() == Some("steps") {
        // The plan arrives on stdin; the exit code is the plan's, not a usage error's.
        if !rest.is_empty() {
            return Err("steps takes its JSON plan on stdin".into());
        }
        let code = pg_worker_core::remote_steps::execute(std::io::stdin(), &mut std::io::stdout())
            .map_err(|error| {
                format!(
                    "REFUSE steps pg-spawnd {}: {}",
                    env!("CARGO_PKG_VERSION"),
                    error.escape_debug()
                )
            })?;
        if code != 0 {
            let _ = out.flush();
            std::process::exit(code);
        }
        return Ok(());
    }
    if matches!(
        verb.as_deref(),
        Some("runs" | "record-publish" | "record-recover" | "reconcile-supervisors" | "replay-b16")
    ) {
        return crate::lifecycle_cli::execute(verb.as_deref().unwrap(), &rest, out);
    }
    if verb.as_deref() == Some("check-install") {
        return crate::install_check::execute(rest, out);
    }
    if verb.as_deref() == Some("context-usage") {
        return crate::context_usage::execute(&rest, out);
    }
    if verb.as_deref() == Some("openhands-profile") {
        return crate::openhands_profiles::execute(&rest, std::io::stdin().lock(), out);
    }
    if verb.as_deref() == Some("postgres-keeper-source") && rest.is_empty() {
        return crate::postgres_test_source::execute(std::io::stdin().lock(), out);
    }
    if verb.as_deref() == Some("postgres-tests") {
        let [head] = rest.as_slice() else {
            return Err("usage: postgres-tests HEAD".into());
        };
        return crate::postgres_test_source::list(head, out);
    }
    if verb.as_deref() == Some("worker-liveness") {
        return crate::worker_liveness::execute(&rest, out);
    }
    if verb.as_deref() == Some("worker-maintenance") {
        return crate::worker_liveness::maintenance(&rest, out);
    }
    if verb.as_deref() == Some("worker-active-runs") {
        return crate::worker_liveness::inventory(&rest, out);
    }
    if verb.as_deref() == Some("package-sample") {
        return crate::package_probe::worker_sample(&rest, out);
    }
    if verb.as_deref() == Some("ledger-report") {
        return crate::writer_ledger::report(rest, out);
    }
    if verb.as_deref() == Some("finish-late-review") {
        return crate::late_review::execute(rest);
    }
    if verb.as_deref() == Some("lane-admit") {
        return crate::lane_admit::execute(&rest, std::io::stdin(), out);
    }
    if verb.as_deref() == Some("native-writer-policy") {
        return crate::native_writer_policy::execute(&rest, std::io::stdin(), out);
    }
    if verb.as_deref() == Some("overflow-placed-base") {
        let [head] = rest.as_slice() else {
            return Err("overflow-placed-base requires the pinned checkout head".into());
        };
        let reference: Option<String> = serde_json::from_reader(std::io::stdin().lock())
            .map_err(|_| "invalid overflow base ref")?;
        let base = reference
            .as_deref()
            .filter(|name| !name.is_empty())
            .unwrap_or(head);
        return writeln!(out, "{base}").map_err(|error| error.to_string());
    }
    if verb.as_deref() == Some("codex-approval") {
        let [home] = rest.as_slice() else {
            return Err("codex-approval requires the Codex home".into());
        };
        return writeln!(
            out,
            "{}",
            pg_worker_core::host_readiness::unattended_codex_approval(std::path::Path::new(home))
        )
        .map_err(|error| error.to_string());
    }
    if verb.as_deref() == Some("codex-start-delay") {
        let [state, now, loaded] = rest.as_slice() else {
            return Err("codex-start-delay requires the state path, time and load flag".into());
        };
        let now = now.parse().map_err(|_| "invalid Codex start time")?;
        let loaded = loaded.parse().map_err(|_| "invalid Codex load flag")?;
        let delay =
            pg_worker_core::codex_start_window::reserve(std::path::Path::new(state), now, loaded)
                .map_err(|error| error.to_string())?;
        return writeln!(out, "{delay}").map_err(|error| error.to_string());
    }
    if verb.as_deref() == Some("review-cleanup-owner") {
        let [role, status, cancelled] = rest.as_slice() else {
            return Err(
                "review-cleanup-owner requires role, job status, and the cancellation marker path"
                    .into(),
            );
        };
        return writeln!(
            out,
            "{}",
            pg_worker_core::review_completion::cleanup_owner_can_finish(
                role,
                status,
                std::path::Path::new(cancelled)
            )
        )
        .map_err(|error| error.to_string());
    }
    if verb.as_deref() == Some("test-inventory") {
        return crate::test_inventory::execute(&rest, std::io::stdin(), out);
    }
    if verb.as_deref() == Some("native-writer") {
        return crate::native_writer_host::execute(rest);
    }
    if verb.as_deref() == Some("writer-stop") {
        return crate::writer_control::stop_cli(rest);
    }
    if verb.as_deref() == Some("writer-resume") {
        return crate::native_writer_host::resume_saved(rest);
    }
    if verb.as_deref() == Some("writer-recover") {
        return crate::native_writer_host::recovery::execute(&rest, out);
    }
    if verb.as_deref() == Some("resume") {
        return crate::native_writer_host::resume(rest, out);
    }
    #[cfg(unix)]
    if verb.as_deref() == Some("resume-local") {
        return crate::native_writer_remote_resume::launch(&rest, std::io::stdin(), out);
    }
    if verb.as_deref() == Some("steer-local") {
        return crate::native_steer::local_cli(&rest, std::io::stdin(), out);
    }
    if verb.as_deref() == Some("agents-view") {
        return crate::agent_view::execute(rest, out);
    }
    if verb.as_deref() == Some("health") {
        return crate::health_cli::execute(rest, out);
    }
    if verb.as_deref() == Some("land-go") {
        return crate::land_go_shell::execute(rest, out);
    }
    if verb.as_deref() == Some("check-manage-key") {
        return crate::manage_key_alert::execute(rest, out);
    }
    if matches!(verb.as_deref(), Some("probe" | "serve" | "shim"))
        && rest.first().is_some_and(|arg| is_help(arg))
    {
        writeln!(out, "{USAGE}").map_err(|e| e.to_string())?;
        return Ok(());
    }
    if let Some(name @ ("review-parts" | "review-route")) = verb.as_deref() {
        if !rest.is_empty() {
            return Err(format!("{name} reads its request from standard input"));
        }
        let tool = if name == "review-route" {
            "plangraph_agent_route"
        } else {
            "plangraph_agent_spawn"
        };
        return crate::review_part_cli::run(out, tool);
    }
    let rest = rest.into_iter();
    match verb.as_deref() {
        Some("settings-web") => crate::settings_web::run(rest.collect()),
        Some("probe") => parse_probe(rest, out, reader),
        Some("serve") => parse_serve(rest),
        Some("shim") => parse_shim(rest),
        _ => Err(USAGE.into()),
    }
}

/// Publish optional pytest diagnostics using the shared private atomic writer.
fn publish_slowest_snapshot(args: &[String], input: impl std::io::Read) -> Result<(), String> {
    use std::io::Read as _;
    let [path] = args else {
        return Err("usage: pg-spawnd ci-slowest-snapshot FILE < snapshot.txt".into());
    };
    const MAX_BYTES: u64 = 1024 * 1024;
    let mut bytes = Vec::new();
    input
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("slowest snapshot exceeds one MiB".into());
    }
    pg_worker_core::run::record_io::atomic_write_private(std::path::Path::new(path), &bytes)
        .map_err(|error| format!("publish slowest snapshot: {error}"))
}

pub(crate) fn run(
    args: impl IntoIterator<Item = OsString>,
    reader: impl FnOnce(&str) -> Result<HostProbe, HostProbeError>,
) -> i32 {
    let mut out = std::io::stdout();
    if let Err(error) = execute(args.into_iter().collect(), &mut out, reader) {
        eprintln!("{error}");
        return 2;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_probe(id: &str) -> Result<HostProbe, HostProbeError> {
        Ok(HostProbe {
            host_id: id.into(),
            os: "fixture".into(),
            mem_total_mb: 2,
            mem_available_mb: 1,
            swap_total_mb: 0,
            swap_free_mb: 0,
            cpus: 1,
            load1: None,
            load5: None,
            load15: None,
            psi_mem_avg10: None,
            psi_cpu_avg10: None,
            swap_in_pages: None,
            ts_ms: 0,
        })
    }

    fn call(args: &[&str]) -> (Result<(), String>, String) {
        let mut out = Vec::new();
        let result = execute(
            args.iter().map(OsString::from).collect(),
            &mut out,
            fixture_probe,
        );
        (result, String::from_utf8(out).expect("utf-8"))
    }

    #[test]
    fn native_resume_refuses_unknown_run() {
        let temp = tempfile::tempdir().unwrap();
        let (result, output) = call(&[
            "resume",
            "run-fixture",
            "--state",
            temp.path().to_str().unwrap(),
            "--prompt-file",
            "unused",
        ]);
        assert_eq!(result, Err("unknown run id".into()));
        assert!(output.is_empty());
    }

    #[test]
    fn probe_error_exits_two() {
        assert_eq!(
            run(
                ["probe", "--json", "--host-id", "code"].map(OsString::from),
                |_| { Err(HostProbeError::Invalid("MemTotal:")) }
            ),
            2
        );
    }

    #[test]
    fn fixture_probe_succeeds_with_one_json_object() {
        let (result, out) = call(&["probe", "--json", "--host-id", "code"]);
        assert_eq!(result, Ok(()));
        assert!(out.ends_with('\n'), "one trailing newline");
        let body = out.trim_end_matches('\n');
        assert!(!body.contains('\n'), "exactly one line");
        let value: serde_json::Value = serde_json::from_str(body).expect("exactly one JSON object");
        assert!(value.is_object());
        assert_eq!(value["host_id"], "code");
        assert_eq!(value["os"], "fixture");
    }

    #[test]
    fn help_as_first_arg_prints_usage_and_exits_zero() {
        let (result, out) = call(&["--help"]);
        assert_eq!(result, Ok(()));
        assert!(out.contains(USAGE));
        let (result, out) = call(&["-h"]);
        assert_eq!(result, Ok(()));
        assert!(out.contains(USAGE));
    }

    #[test]
    fn help_as_verb_first_arg_prints_usage_and_exits_zero() {
        for verb in ["probe", "serve", "shim"] {
            for flag in ["--help", "-h"] {
                let (result, out) = call(&[verb, flag]);
                assert_eq!(result, Ok(()), "{verb} {flag}");
                assert!(out.contains(USAGE));
            }
        }
    }

    #[test]
    fn help_elsewhere_is_unknown_flag_exits_two() {
        for args in [
            &["probe", "--json", "--help"][..],
            &["probe", "--host-id", "code", "--help"][..],
            &["probe", "--json", "--host-id", "code", "-h"][..],
        ] {
            let (result, _) = call(args);
            assert_eq!(result, Err("unknown or duplicate flag".into()), "{args:?}");
            assert_eq!(run(args.iter().map(OsString::from), fixture_probe), 2);
        }
    }

    #[test]
    fn help_as_host_id_value_is_that_value() {
        for flag in ["-h", "--help"] {
            let args = ["probe", "--json", "--host-id", flag];
            let (result, out) = call(&args);
            assert_eq!(result, Err("missing or invalid --host-id".into()));
            assert!(out.is_empty(), "no usage for {flag} as value");
        }
    }

    #[test]
    fn unknown_verb_exits_two_with_usage() {
        let (result, _) = call(&["frobnicate"]);
        assert_eq!(result, Err(USAGE.into()));
        let (result, _) = call(&[]);
        assert_eq!(result, Err(USAGE.into()));
    }
}

#[cfg(test)]
#[path = "install_check_tests.rs"]
mod install_check_tests;
