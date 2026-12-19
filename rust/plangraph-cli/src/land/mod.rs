//! Landing by code: the state of main, the train builder, the red-train split and the stage timeline.
pub mod accept;
mod accept_policy;
#[cfg(test)]
mod accept_tests;
mod admission;
mod alpha;
mod alpha_main;
#[cfg(test)]
mod alpha_tests;
pub mod beta_push;
pub mod build;
#[cfg(test)]
mod build_tests;
mod chain;
mod ci_full;
pub mod cli;
pub mod combine;
mod cut;
#[cfg(test)]
mod cut_check_tests;
mod cut_gate;
#[cfg(test)]
mod cut_preflight_tests;
mod cut_ref;
#[cfg(test)]
mod cut_tests;
pub(crate) mod delivery;
pub mod delta;
pub mod deploy;
pub mod deploy_apply;
#[cfg(test)]
mod deploy_apply_tests;
pub mod deploy_approval;
#[cfg(test)]
mod deploy_approval_tests;
pub mod deploy_derive;
#[cfg(test)]
mod deploy_derive_tests;
#[cfg(test)]
mod deploy_evidence_tests;
mod deploy_guard;
#[cfg(test)]
mod deploy_guard_tests;
pub mod deploy_host;
mod deploy_host_check;
mod deploy_parts;
#[cfg(all(test, unix))]
mod deploy_path_tests;
mod deploy_plan_cli;
pub mod deploy_post;
#[cfg(test)]
mod deploy_post_cleanup_tests;
#[cfg(test)]
mod deploy_post_tests;
mod deploy_probe;
#[cfg(target_os = "linux")]
pub(crate) mod deploy_process_reader;
pub mod deploy_run;
pub(crate) mod deploy_telemetry;
#[cfg(test)]
mod deploy_tests;
mod deploy_timer_block;
#[cfg(test)]
mod deploy_timer_block_tests;
pub mod deploy_train;
mod docs_audit;
mod docs_fold;
mod docs_fold_git;
mod driver;
mod failure_attribution;
pub mod finish;
mod finish_cli;
pub mod finish_row;
mod full_stamp;
pub mod git;
mod go_collect;
mod go_collect_cli;
mod go_document;
mod go_land;
#[cfg(test)]
mod go_land_tests;
mod go_publish;
mod go_statement;
mod new_ci_jobs;
mod prior_ci;
pub use go_statement::run_cli as go_statement_cli;
#[cfg(test)]
mod go_statement_tests;
pub mod go_verify;
#[cfg(test)]
mod go_verify_schema_tests;
#[cfg(test)]
mod go_verify_tests;
mod join_check;
#[cfg(test)]
mod join_check_tests;
mod join_regressions;
pub mod keeper_schema;
#[cfg(test)]
mod keeper_schema_tests;
pub mod lane_cleanup;
mod lane_guard;
mod lane_probe;
mod lane_proof;
pub mod main_gh;
#[cfg(test)]
mod main_gh_tests;
pub mod main_state;
#[cfg(test)]
mod main_state_tests;
mod merge_body;
mod own_replay;
mod parallel;
mod push;
pub mod registrar;
#[cfg(test)]
mod registrar_tests;
mod remerge;
pub mod require_migration;
#[cfg(test)]
mod require_migration_tests;
pub(crate) mod reseat;
pub mod resolve;
#[cfg(test)]
mod resolve_tests;
pub mod review_missing;
pub(crate) mod review_retry;
pub mod split;
#[cfg(test)]
mod split_tests;
mod tick;
mod tick_forge;
mod tick_recovery;
pub mod timeline;
#[cfg(test)]
mod timeline_tests;
pub mod train;
mod train_pace;
#[cfg(test)]
mod train_replay_tests;
#[cfg(test)]
mod train_tests;
pub(crate) mod waiting;

/// Check earlier CI failures and new job proofs for a push eligible to start CI.
pub fn check_ci_push(repo: &std::path::Path, branch: &str, head: &str) -> Result<(), String> {
    prior_ci::require(repo, branch, head)?;
    if matches!(branch, "beta" | "beta-2") {
        for proof in new_ci_jobs::check_beta(repo, head)? {
            println!("{proof}");
        }
    }
    Ok(())
}
