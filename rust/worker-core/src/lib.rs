//! Engine-free core of a worker that runs coding-agent attempts for cards.
//!
//! No network, no orchestration engine, no keeper calls: only worktrees,
//! checks, confinement, exit classification, retry policy and process
//! supervision.

#[cfg(test)]
#[path = "../../test_support/python.rs"]
mod test_python;

pub mod activity;
pub mod admission;
pub mod batch_steps;
pub mod budget;
pub mod check;
pub mod check_role;
pub mod codex_start_window;
pub mod config;
pub mod confine;
pub mod cpu;
#[cfg(target_os = "linux")]
pub mod cpu_linux;
pub mod diffscan;
#[cfg(target_os = "linux")]
mod disk_growth;
pub mod disk_hygiene;
pub mod disk_pressure;
pub mod disk_runtime;
#[cfg(target_os = "linux")]
pub mod disk_watermark;
pub mod env_check;
pub mod events;
#[cfg(all(unix, any(test, feature = "test-support")))]
pub mod executable_test_support;
pub mod exit_class;
pub mod exports;
pub mod finalize;
pub mod finalize_promote;
pub mod finalize_publish;
pub mod fleet_alarm_delivery;
pub mod fleet_cap_resolver;
pub mod fleet_foundation_tick;
pub mod fleet_owner_lease;
pub mod fleet_owner_store;
pub mod fleet_owner_transition;
pub mod fleet_recycle_retain;
pub mod fleet_router_hysteresis;
pub mod fleet_router_signals;
pub mod fleet_seat_probe;
pub mod fleet_seat_supply;
pub mod fleet_series;
pub mod fleet_stale_pair_alert;
pub mod fleet_stale_pair_delivery;
pub mod fleet_window_catalog;
pub mod flow_collect;
pub mod git;
pub mod hash;
pub mod health;
pub mod health_family;
pub mod health_rates;
pub mod health_until;
pub mod host_command;
pub mod host_idle;
pub mod host_launch;
pub mod host_link;
pub mod host_metrics;
pub mod host_overflow;
pub mod host_policy_copy;
pub mod host_probe;
pub mod host_profile;
pub mod host_projection;
pub mod host_projection_cli;
pub mod host_readiness;
pub mod hosts;
pub mod idle_targets;
pub mod janitor;
pub mod lab_profile;
pub mod lane_delete;
pub mod lane_repo;
pub mod live_probe;
pub mod lockfile;
pub mod main_target;
pub mod merged_sweep;
pub mod muse;
pub mod outcome;
pub mod package_placement;
pub mod packet;
pub mod pathjail;
pub mod placement_rule_bridge;
pub mod placement_rule_store;
pub mod placement_rules;
pub mod private_targets;
pub mod probe;
#[cfg(unix)]
mod proc_mounts;
pub mod pytest_postgres;
#[cfg(target_os = "linux")]
pub use proc_mounts::filesystem_type_at;
#[cfg(unix)]
mod reap_journal;
#[cfg(unix)]
mod reap_run_dirs;
#[cfg(unix)]
pub mod reaper;
pub mod redact;
mod redact_tokens;
pub mod remote_steps;
pub mod rust_build;
mod shared_target;
pub mod sweep_facts;
mod sweep_runs;
pub use sweep_runs::finished as run_finished;
pub use sweep_runs::pending_recovery as pending_writer_recovery;
#[cfg(windows)]
mod disk_runtime_windows;
pub mod unit_refs;
pub mod work_copies;
pub mod work_disks;
pub mod worker_host;
/// Minimum body length redacted for the `gh[pousr]_` token family.
pub const GITHUB_TOKEN_BODY_FLOOR: usize =
    match redact_tokens::github_token_body_floor(redact_tokens::SPECS) {
        Some(floor) => floor,
        None => panic!("missing gh[pousr]_ token policy"),
    };
pub mod buildid;
pub mod changelog_docs;
pub mod fast_check_stamp;
mod redact_wrapped;
pub mod reset;
pub mod retired;
pub mod retired_orders;
pub mod review_completion;
pub mod review_leg_limits;
pub mod review_run;
pub mod review_split;
pub mod review_text;
pub mod run;
pub mod sandbox_env;
mod sandbox_push;
pub mod scope;
pub mod seat_pool;
pub mod shadow_follow;
pub mod shadow_seed;
pub mod slots;
pub mod stall;
pub mod test_postgres;
pub mod test_process;
pub mod turn_budget;
pub mod watch;
pub mod windows_ci_commands;
pub mod work_mode;
pub mod work_mode_auto;
pub mod workspace;
pub mod workspace_bundle;
pub mod workspace_launch;
pub mod workspace_resolver;
pub mod workspace_verify;
pub mod worktree;
pub mod writer_blob;
mod writer_changelog;
pub mod writer_cleanup;
mod writer_docs_coverage;
pub mod writer_docs_map;
mod writer_docs_map_snapshot;
pub mod writer_families;
pub mod writer_prompt;
pub mod writer_result;
pub mod writer_salvage;
pub mod writer_sanitize;
pub mod writer_secret;
pub mod wsl;

pub mod fleet_foundation_hysteresis;
pub mod fleet_foundation_seats;
#[cfg(test)]
pub(crate) mod testutil;

#[cfg(test)]
mod test_repo_guard;

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub mod git_test_support;

#[cfg(target_os = "linux")]
mod affected_scratch;
pub mod cargo_bin;
pub mod cargo_build_target;
pub mod cargo_cache;
pub mod cargo_pool;
mod cargo_pool_telemetry;
mod cargo_pool_trim;
pub mod cargo_run_target;
mod cargo_target_links;
pub mod claude_job_reports;
pub mod cleanup_policy;
pub mod compiler_cache;
#[cfg(target_os = "linux")]
mod disk_finished_runs;

#[cfg(any(test, all(windows, target_arch = "x86_64")))]
pub mod orphan_keepalives;
