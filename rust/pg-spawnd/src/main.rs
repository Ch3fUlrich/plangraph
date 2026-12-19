#[cfg(test)]
#[path = "../../test_support/build_host.rs"]
mod build_host;
#[cfg(test)]
#[path = "../../test_support/python.rs"]
mod test_python;

mod adapter;
mod agent_view;
mod agent_view_projection;
mod attempt_coverage;
mod attempt_outcome;
mod base_admission;
mod card_sandbox;
mod cli;
mod cli_review;
mod context_usage;
mod doctor_sources;
mod empty_diff;
#[cfg(test)]
mod error_tests;
mod errors;
mod evidence;
mod evidence_row;
mod fleet_snapshot;
mod gitconfig_guard;
#[cfg(target_os = "linux")]
mod hand_run;
mod health_cli;
mod health_report;
mod health_report_placement;
mod health_report_rows;
mod host_tools;
mod install_check;
mod jobs;
mod lab;
mod land_go;
mod land_go_shell;
#[cfg(test)]
mod land_go_tests;
mod landing_journal_cli;
mod lane_admit;
mod late_review;
mod launch;
mod launch_admission;
mod leg_ref;
mod lifecycle_cli;
mod manage_key_alert;
#[cfg(target_os = "linux")]
mod mcp_helpers;
#[cfg(target_os = "linux")]
mod mcp_owned;
mod mcp_receipts;
mod memory_legs;
mod muse;
#[cfg(all(test, unix))]
mod named_host_spawn_tests;
mod native_batch_admission;
mod native_review_verdict;
mod native_steer;
mod native_writer;
mod native_writer_host;
mod native_writer_policy;
#[cfg(unix)]
mod native_writer_remote_resume;
mod native_writer_sandbox;
mod native_writer_scope;
mod native_writer_tool;
mod native_writer_tools;
mod openhands_profiles;
mod overflow_placement;
mod place;
mod placement;
mod placement_admission;
mod plan_start;
mod postgres_test_source;
mod pre_review;
mod prompt;
mod prompt_git;
mod prompt_prefix;
use pg_spawnd::{pyjson, role_header};
mod reconcile;
#[allow(dead_code)]
mod reconcile_attach;
#[cfg(unix)]
#[allow(dead_code)] // Callable bridges; locked startup ownership follows separately.
mod reconcile_backend;
#[cfg(any(target_os = "linux", windows))]
mod reconcile_scope_proof;
mod reconcile_serve;
mod reconcile_store;
mod reconcile_time;
#[cfg(unix)]
#[allow(dead_code)]
mod reconcile_watch;
mod records;
mod records_ps;
mod review_artifacts;
mod review_cargo;
mod review_check_receipt;
#[cfg(test)]
mod review_check_receipt_tests;
mod review_citation;
mod review_health;
mod review_order_catalog;
mod review_part_cli;
mod review_part_executor;
mod review_part_families;
mod review_part_keeper;
mod review_part_scope;
mod review_part_shadow;
mod review_retry;
mod review_split;
mod review_test_evidence;
mod round_progress;
mod round_replan;
mod round_replan_ports;
mod route_utility_shadow;
mod run_owner_client;
mod run_query_cli;
mod runs;
mod seat_admission;
mod seat_fallback;
mod serve;
mod serve_options;
mod settings_web;
mod shim;
mod spawn;
use pg_spawnd::state;
mod package_probe;
#[cfg(test)]
mod state_tests;
mod test_inventory;
mod tools;
#[cfg(unix)]
mod transport_unix;
#[cfg(windows)]
mod transport_windows;
mod work_mode_config;
mod work_mode_settings;
mod worker_liveness;
mod writer_control;
mod writer_ledger;

use pg_worker_core::host_probe::probe;

/// Dispatch local commands before starting the spawner transport.
fn main() {
    if std::env::var_os("PG_SPAWND_INSTALLED_LAUNCHER").is_some() {
        // The launcher selects compatibility routing once. Its Python adapter invokes
        // pg-spawnd in daemon mode for owner journals and record publication.
        std::env::remove_var("PG_SPAWND_INSTALLED_LAUNCHER");
        if let Ok(path) = std::env::current_exe() {
            std::env::set_var("PLANGRAPH_LIFECYCLE_PUBLISHER", path);
        }
        let args: Vec<_> = std::env::args_os().skip(1).collect();
        if let Some(result) = run_query_cli::installed(&args, &mut std::io::stdout()) {
            std::process::exit(match result {
                Ok(code) => code,
                Err(error) => {
                    eprintln!("{error}");
                    2
                }
            });
        }
    }
    #[cfg(target_os = "linux")]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("mcp-owned")) {
        match mcp_owned::run(&std::env::args().skip(2).collect::<Vec<_>>()) {
            Ok(code) => std::process::exit(code),
            Err(error) => {
                eprintln!("pg-spawnd mcp-owned: {error}");
                std::process::exit(2);
            }
        }
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("genconfig")) {
        std::process::exit(pg_worker_core::host_projection_cli::run(
            std::env::args_os().skip(2),
        ));
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("uv-guard")) {
        std::process::exit(pg_spawnd::uv_guard::run(
            std::env::args_os().skip(2).collect(),
        ));
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("launch-landing-journal"))
    {
        std::process::exit(landing_journal_cli::run(
            std::env::args_os().skip(2).collect(),
        ));
    }
    if std::env::args_os().skip(1).eq(["windows-ci-commands"]) {
        match pg_worker_core::windows_ci_commands::run() {
            Ok(commands) => println!("{commands}"),
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(2);
            }
        }
        return;
    }
    #[cfg(target_os = "linux")]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("session")) {
        let ops = match pg_spawnd::host_policy::session_ops_dir() {
            Ok(ops) => ops,
            Err(error) => {
                eprintln!("fleet-launch: {error}");
                std::process::exit(2);
            }
        };
        std::process::exit(pg_spawnd::session::run(
            std::env::args().skip(2).collect(),
            &ops,
        ));
    }
    #[cfg(target_os = "linux")]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("session-lifecycle")) {
        let ops = match pg_spawnd::host_policy::session_ops_dir() {
            Ok(ops) => ops,
            Err(error) => {
                eprintln!("session-lifecycle: {error}");
                std::process::exit(2);
            }
        };
        std::process::exit(pg_spawnd::session::lifecycle_cli::main(
            &std::env::args().skip(2).collect::<Vec<_>>(),
            &ops,
        ));
    }
    #[cfg(target_os = "linux")]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("round-watch")) {
        std::process::exit(pg_spawnd::session::round_cli::main(
            &std::env::args().skip(2).collect::<Vec<_>>(),
        ));
    }
    #[cfg(windows)]
    if let Ok(path) = std::env::current_exe() {
        pg_worker_core::run::job_holder_windows::set_holder_path(path);
    }
    #[cfg(windows)]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("__job-holder")) {
        std::process::exit(pg_worker_core::run::job_holder_windows::helper());
    }
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if matches!(
        run_query_cli::command(&args),
        Some("serve" | "wait" | "status" | "result" | "ps")
    ) && std::env::var_os("PLANGRAPH_LIFECYCLE_PUBLISHER").is_none()
    {
        if let Ok(path) = std::env::current_exe() {
            std::env::set_var("PLANGRAPH_LIFECYCLE_PUBLISHER", path);
        }
    }
    std::process::exit(cli::run(args, probe));
}
