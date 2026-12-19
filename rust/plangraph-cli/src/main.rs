mod bootstrap_memory_copy;
mod router_liveness;
mod skill_fit;
mod snapshot_health;
mod work_root;
mod writer_launch;

use plangraph_cli::{base_fresh, env, feeder, setup};
use std::path::PathBuf;

mod keeper_restart;
mod port_commands;

fn main() {
    std::process::exit(run());
}
/// Dispatch the installed CLI and return the selected command's exit status.
fn run() -> i32 {
    let mut native_args = std::env::args_os().skip(1);
    if native_args.next().as_deref() == Some(std::ffi::OsStr::new("genconfig")) {
        return pg_worker_core::host_projection_cli::run(native_args);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let [keeper, define, compat, flags @ ..] = args.as_slice() {
        if keeper == "keeper" && define == "define" && compat == "--compat-preview" {
            return plangraph_cli::keeper_define::run_compat(flags);
        }
    }
    if args.first().is_some_and(|arg| arg == "launch") {
        return plangraph_cli::plan_order_launch::run(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("spawn-writer") {
        return writer_launch::run(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("skill") {
        return skill_fit::run(&args[1..]);
    }
    if args.first().is_some_and(|arg| arg == "work-root") {
        return plangraph_cli::site::observe_command("work-root", || work_root::run(&args[1..]));
    }
    if args
        .first()
        .is_some_and(|command| command == "bootstrap-memory-copy")
    {
        return bootstrap_memory_copy::run(&args[1..]);
    }
    if args.first().is_some_and(|arg| arg == "affected-test-run") {
        return plangraph_cli::affected_test_run::run();
    }
    if let Some(code) = port_commands::dispatch(&args) {
        return code;
    }
    if args.first().map(String::as_str) == Some("brief-tests") {
        return plangraph_cli::brief_tests::run(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("fleet-msg") {
        return plangraph_cli::fleet_msg::run(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("flow-snapshot") {
        return plangraph_cli::flow_snapshot::cli(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("snapshot-health") {
        return snapshot_health::run(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("handoff-form") {
        return plangraph_cli::handoff_form::run(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("lessons") {
        return plangraph_cli::lessons::run(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("evidence") {
        return plangraph_cli::evidence::run(&args[1..]);
    }
    if args.first().is_some_and(|arg| arg == "keeper-outbox") {
        return plangraph_cli::keeper_outbox::run(&args[1..]);
    }
    if args
        .first()
        .is_some_and(|command| command == "keeper-restart")
    {
        return keeper_restart::run(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("omniroute-go") {
        return plangraph_cli::omniroute_go::run(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("ci") {
        return plangraph_cli::ci_select::run(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("fast-checks") {
        return plangraph_cli::fast_checks::run(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("router") {
        return plangraph_cli::router_batch::run(&args[1..]);
    }
    if matches!(args.as_slice(), [batch, audit, ..] if batch == "batch" && audit == "audit") {
        return plangraph_cli::batch_audit::run(&args[2..]);
    }
    if args.first().map(String::as_str) == Some("batch-size") {
        return plangraph_cli::batch_size::run(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("bench-fetch") {
        return plangraph_cli::bench_fetch::cli(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("route-shadow") {
        return plangraph_cli::route_shadow::cli(&args[1..]);
    }
    if args.first().is_some_and(|arg| arg == "review-pack") {
        return plangraph_cli::review_pack::run(&args[1..]);
    }
    if args.first().is_some_and(|arg| arg == "test-vacuity") {
        return plangraph_cli::test_vacuity::run(&args[1..]);
    }
    if args.first().is_some_and(|arg| arg == "probe-ledger") {
        return plangraph_cli::probe_ledger::run(&args[1..]);
    }
    if args == ["review", "missing", "--input"] {
        return plangraph_cli::land::review_missing::run();
    }
    if let [review, inspect, state, id] = args.as_slice() {
        if review == "review" && inspect == "inspect-run" {
            return match pg_worker_core::review_run::inspect(std::path::Path::new(state), id) {
                Ok(report) => {
                    println!("{report}");
                    0
                }
                Err(error) => {
                    eprintln!("plangraph review: {error}");
                    2
                }
            };
        }
    }
    if args.first().map(String::as_str) == Some("review") {
        return plangraph_cli::site::observe_command("review", || {
            plangraph_cli::review::run(&args[1..])
        });
    }
    if args.first().map(String::as_str) == Some("host-sync") {
        let rest: Vec<std::ffi::OsString> = std::env::args_os().skip(2).collect();
        if plangraph_cli::host_sync::is_rollout_preview(&rest) {
            return plangraph_cli::host_sync::run_cli(&rest);
        }
        return plangraph_cli::site::observe_command("host-sync", || {
            plangraph_cli::host_sync::run_cli(&rest)
        });
    }
    if args.first().map(String::as_str) == Some("install-router-liveness") {
        return router_liveness::run(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("host-link-deliver") {
        return plangraph_cli::host_link_bridge::cli(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("land-timeline") {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .unwrap_or_default();
        return plangraph_cli::land::timeline::run(&home, &args[1..]);
    }
    if args.first().map(String::as_str) == Some("land-train") {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .unwrap_or_default();
        if args.get(1).is_some_and(|arg| arg == "check") {
            return plangraph_cli::site::observe_command("land-train-check", || {
                plangraph_cli::land::cli::run(&home, &args[1..])
            });
        }
        return plangraph_cli::land::cli::run(&home, &args[1..]);
    }
    if args
        .first()
        .is_some_and(|command| command == "go-statement")
    {
        return plangraph_cli::land::go_statement_cli(&args[1..]);
    }
    if args
        .first()
        .is_some_and(|command| command == "keeper-policy")
    {
        return plangraph_cli::keeper_policy::run(&args[1..]);
    }
    if args
        .first()
        .is_some_and(|command| command == "routing-policy")
    {
        return plangraph_cli::routing_policy::run(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("lane-cleanup") {
        return plangraph_cli::land::lane_cleanup::run(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("main-state") {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .unwrap_or_default();
        return plangraph_cli::land::main_gh::run(&home, &args[1..]);
    }
    if let Some(code) = plangraph_cli::site::cli(&args) {
        return code;
    }
    if let Some(code) = plangraph_cli::watchers::cli(&args) {
        return code;
    }
    if let Some(code) = plangraph_cli::wait::cli(&args) {
        return code;
    }
    if let Some(code) = plangraph_cli::wait_pid::cli(&args) {
        return code;
    }
    if let [command, path] = args.as_slice() {
        if command == "batch-merge-check" {
            return match plangraph_cli::batch_merge::run(std::path::Path::new(path)) {
                Ok(message) => {
                    println!("{message}");
                    0
                }
                Err(reason) => {
                    eprintln!("{reason}");
                    1
                }
            };
        }
    }
    if args == ["--version"] {
        println!("plangraph {}", env!("CARGO_PKG_VERSION"));
        return 0;
    }
    if args.first().is_some_and(|s| s == "codex-host-readiness") {
        return plangraph_cli::codex_readiness::run(&args[1..]);
    }
    #[cfg(all(windows, target_arch = "x86_64"))]
    if args.first().is_some_and(|arg| arg == "orphan-keepalives") {
        return pg_worker_core::orphan_keepalives::cli(&args[1..]);
    }
    if let [command, repo] = args.as_slice() {
        if command == "base-fresh" {
            return base_fresh::run(repo);
        }
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    let Some(home) = home else {
        eprintln!("home unavailable");
        return 2;
    };
    if args.first().is_some_and(|arg| arg == "deploy-status") {
        return plangraph_cli::deploy_manifest::report::run(&home, &args[1..]);
    }
    let env_path = std::env::var_os("PLANGRAPH_ENV_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config/plangraph/plangraph.env"));
    let effective = match env::load(&env_path, std::env::vars()) {
        Ok(values) => values,
        Err(error) => {
            eprintln!("{error}");
            return 2;
        }
    };
    #[cfg(unix)]
    if matches!(args.as_slice(), [keeper, command, ..] if keeper == "keeper" && command == "commit-remap")
    {
        return match plangraph_cli::keeper_commit_remap::run(&effective, &args[2..]) {
            Ok(report) => {
                println!("{report}");
                0
            }
            Err(error) => {
                eprintln!("keeper commit-remap: {error}");
                2
            }
        };
    }
    #[cfg(unix)]
    if matches!(args.as_slice(), [keeper, command, ..] if keeper == "keeper" && command == "commit-map")
    {
        return match plangraph_cli::keeper_commit_map::cli(&effective, &args[2..]) {
            Ok(report) => {
                println!("{report}");
                0
            }
            Err(error) => {
                eprintln!("{error}");
                2
            }
        };
    }
    if args.first().is_some_and(|arg| arg == "spec") {
        return plangraph_cli::spec::run(&effective, &args[1..]);
    }
    if matches!(args.as_slice(), [keeper, define, ..] if keeper == "keeper" && define == "define") {
        return plangraph_cli::keeper_define::run(&effective, &args[2..]);
    }
    if args == ["keeper", "brief-stats"] {
        return match plangraph_cli::keeper_events::brief_stats(&effective) {
            Ok(report) => {
                print!("{report}");
                0
            }
            Err(error) => {
                eprintln!("{error}");
                2
            }
        };
    }
    if matches!(args.as_slice(), [keeper, events, ..] if keeper == "keeper" && events == "events") {
        return match plangraph_cli::keeper_events::cli(&effective, &args[2..]) {
            Ok(page) => {
                println!(
                    "{}",
                    serde_json::to_string(&page).expect("serializable event page")
                );
                0
            }
            Err(error) => {
                eprintln!("{error}");
                2
            }
        };
    }
    if args.first().is_some_and(|s| s == "slices") {
        return plangraph_cli::slices::run(&effective, &args[1..]);
    }
    if args.first().is_some_and(|s| s == "state") {
        return match plangraph_cli::state_shadow::run(&home, &effective, &args[1..]) {
            Ok(()) => 0,
            Err(error) => {
                eprintln!("state: {error}");
                2
            }
        };
    }
    if args.first().is_some_and(|s| s == "baseline") {
        return plangraph_cli::baseline::run(&effective, &args[1..]);
    }
    if matches!(args.as_slice(), [verb] if verb == "oversight-check") {
        return plangraph_cli::oversight::run(&home, &effective, &["run".into(), "--due".into()]);
    }
    if args.first().is_some_and(|s| s == "oversight") {
        return plangraph_cli::oversight::run(&home, &effective, &args[1..]);
    }
    if matches!(args.as_slice(), [batch, form, ..] if batch == "batch" && form == "form") {
        return feeder::form_batches(&home, &effective, &args[2..]);
    }
    if matches!(args.as_slice(), [batch, admit, ..] if batch == "batch" && admit == "admit") {
        return feeder::admit_batch(&effective, &args[2..]);
    }
    if args.first().is_some_and(|s| s == "feed") {
        return feeder::run(&home, &effective, &args[1..]);
    }
    if args.first().is_some_and(|s| s == "quota") {
        return feeder::quota_status(&effective, &args[1..]);
    }
    if args.first().is_some_and(|s| s == "throughput") {
        return plangraph_cli::throughput::run(&home, &effective, &args[1..]);
    }
    if args.first().is_some_and(|s| s == "five-numbers") {
        return plangraph_cli::throughput::weekly::run(&home, &effective, &args[1..]);
    }
    if args.first().is_some_and(|s| s == "reconcile-merged") {
        return plangraph_cli::merge_close::reconcile(&effective, &args[1..]);
    }
    if args.first().is_some_and(|s| s == "merge-close") {
        return plangraph_cli::merge_close::run(&effective, &args[1..]);
    }
    if args.first().is_some_and(|s| s == "landing") {
        return plangraph_cli::landing::run(&effective, &args[1..]);
    }
    if args.first().map(String::as_str) == Some("env")
        && args.get(1).map(String::as_str) == Some("check")
    {
        if args.len() > 2 {
            return env::check_cli(&args[2..]);
        }
        println!("environment checked {} keys", effective.len());
        return 0;
    }
    if args.first().is_some_and(|arg| arg == "runner") {
        return plangraph_cli::runner::run(&home, &args[1..]);
    }
    if let [name, sub, rest @ ..] = args.as_slice() {
        if name == "rust-build" && sub == "env" {
            let primary = rest.first().map(std::path::Path::new);
            for line in pg_worker_core::rust_build::RustBuild::current().env_lines(primary) {
                println!("{line}");
            }
            return 0;
        }
    }
    if args.first().is_some_and(|arg| arg == "ci-watch") {
        return match plangraph_cli::ci_watch::run(&home, &effective, &args[1..]) {
            Ok(()) => 0,
            Err(error) => {
                eprintln!("ci-watch: {error}");
                2
            }
        };
    }
    let (mode, component) = match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["setup", "apply"] => (setup::Mode::Apply, None),
        ["setup", "apply", "--dry-run"] => (setup::Mode::DryRun, None),
        ["setup", "check"] => (setup::Mode::Check, None),
        ["setup", "apply", "--component", name] => (setup::Mode::Apply, Some(*name)),
        ["setup", "apply", "--component", name, "--dry-run"] => (setup::Mode::DryRun, Some(*name)),
        ["setup", "check", "--component", name] => (setup::Mode::Check, Some(*name)),
        _ => {
            eprintln!(
                "usage: plangraph setup apply [--component NAME] [--dry-run] | setup check [--component NAME] | env check | base-fresh <repo> | batch audit --manifest FILE | batch-merge-check FACTS.json | ci-watch [--dry-run] [--keeper] | baseline --keeper-only [--since RFC3339] | slices define FILE | keeper events [--since SEQ] [--limit N] | state wait --role ROLE [--once] | land-timeline | land-train | main-state | lane-cleanup | merge-close [--count | --repos] [--project NAME] | review-pack HEAD INDEX_ID COMPONENT PATH... | test-vacuity [--mutation] BASE HEAD TEST_FILE -- COMMAND [ARG...] | review inspect-run STATE RUN_ID | review --repo <path> --head <sha> [--base origin/main] [--item <key>] [--focus <file>] | rust-build env [CARGO_POOL_PRIMARY] | runner plan|install|check | feed --once [--dry-run] | fleet-msg <ack|status|unanswered> | flow-snapshot [--json] [--out PATH] | throughput | five-numbers REPO EVIDENCE_DIR | keeper-restart CHECKOUT KEEPER_CONFIG MIGRATION_DSN_FILE | quota [--db PATH] | wait-pid (--pid PID | --pid-file PATH) [--expect SUBSTR] [--check | --timeout SECS] | host-sync [--data-dir PATH] [--bin-dir PATH] | host-run [--host ID] CHECKOUT CMD... | host-profile (check|env|drift) PROFILE | keeper --as ROLE ARGS... | resume-digest --role ROLE [...] | doctor site [--limit N] | host-link-deliver | install-router-liveness TARGET CONFIG | evidence <check|index> [EVIDENCE_DIR] | handoff-form check <handoff.md> | lessons search <terms...> [--limit N] | lessons seen <key> --note <text> | skill <fit|check> SOURCE PROJECT NAME | --version"
            );
            return 2;
        }
    };
    let (code, rows) = setup::run_selected(&home, setup::MANIFEST, mode, component);
    for row in rows {
        println!("{row}");
    }
    code
}
