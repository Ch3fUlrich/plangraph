//! Repository files read by Rust builds or tests.

pub(super) const WORKER_INPUTS: &[&str] = &[
    "src/plangraph/config/secret_paths.json",
    "tools/probe_admission_policy_guard.py",
    "rust/test_support/python.rs",
];

const RUST_INPUTS: &[&str] = &[
    "AGENTS.md", // The handoff-form tests compare the skill inventory and integration branches.
    "skills/fleet-handoff/SKILL.md", // The handoff-form tests compare the documented headings.
    "pyproject.toml", // pg-mainff verifies the keeper console-entry inventory.
    "requirements-ci.txt", // plangraph-cli cli tests read the pinned CI requirements.
    "src/plangraph/catalog_data.py",
    "src/plangraph/review/prompt.py", // Rust checks the review output contract against Python.
    "src/plangraph/review/review_brief.md", // Rust review tests read the brief text.
    "tools/hooks/bash_guard.py",      // pg-hook shadow tests replay the Python guard.
    "tools/hooks/context_guard.py",
    "src/plangraph/routing_errors.py",
    ".claude/settings.json", // pg-hook runs the SendMessage hook commands it registers.
    ".mcp.json",             // pg-policy verifies the servers enabled in .claude/settings.json.
    ".plangraph/work-mode.json", // pg-spawnd placement_tools reads the work-mode setting.
    "deploy/feeder/**",
    "deploy/ci-watch/**", // rust/plangraph-cli embeds the job matrix (land::main_gh).
    "deploy/bootstrap.ps1", // Scheduler parity checks read both bootstrap entry points.
    "deploy/bootstrap.sh",
    "deploy/manifest.toml", // the plangraph-cli deploy_manifest tests read it.
    "deploy/systemd/README.md",
    "lessons/catalogue.jsonl", // plangraph-cli lessons_catalogue checks every line's fields.
    "deploy/systemd/disk-hygiene.env.example",
    "deploy/systemd/keeper-backup.env.example",
    "deploy/systemd/pg-ci-watch.service", // a ci_watch test pins its flags.
    "docs/ci-watch.md",                   // the same test pins the documented command.
    "deploy/systemd/pg-disk-hygiene.service",
    "deploy/systemd/pg-feeder.service",
    "deploy/systemd/pg-keeper-backup.service",
    "deploy/systemd/pg-keeper-backup.timer",
    "deploy/systemd/pg-reconcile-merged.service",
    "deploy/systemd/pg-reconcile-merged.timer",
    "deploy/systemd/pg-throughput.service",
    "deploy/systemd/pg-worktree-sweep.service",
    "deploy/systemd/pg-wsl-cache-guard.service",
    "deploy/systemd/pg-wsl-cache-guard.timer",
    "deploy/systemd/plangraph-review-probe.service", // The Rust probe test embeds the unit.
    "deploy/systemd/plangraph-state-shadow@.service",
    "deploy/liveness/router.toml",
    "tools/liveness_watchdog.py",
    "src/plangraph/keeper/errors.py",
    "src/plangraph/keeper/schema_pg.py", // the Rust keeper-schema gate embeds its registry reader.
    "src/plangraph/__init__.py",         // spawnd tests import the package.
    "src/plangraph/fleet_snapshot.py",   // spawnd tests patch its projection binary.
    "src/plangraph/fleet_sync/__main__.py", // pg-policy checks the genconfig entry point.
    "src/plangraph/fleet_sync/genconfig.py",
    "src/plangraph/planner/__init__.py",
    "src/plangraph/planner/routing.py",
    "src/plangraph/planner/benchmarks.py",
    "src/plangraph/planner/route_policy.py",
    "src/plangraph/planner/route_policy.json",
    "src/plangraph/routing_support/catalog_db.py",
    "src/plangraph/routing_support/catalog_seed.py",
    "src/plangraph/routing_support/clients.py",
    "src/plangraph/planner/measured_down.py",
    "src/plangraph/planner/provider_stop.py",
    "src/plangraph/planner/seats.py",
    "src/plangraph/routing_support/liveness.py",
    "src/plangraph/planner/legs.py",
    "src/plangraph/routing_support/__init__.py",
    "src/plangraph/routing_support/catalog_schema.sql",
    "configuration/benchmark_data_pending.json",
    "src/plangraph/routing_support/opencode_overlay.py",
    "src/plangraph/routing_support/opencode_render.py",
    "src/plangraph/routing_support/resolver.py",
    "configuration/opencode/providers.json",
    "configuration/rust_build.toml",
    "src/plangraph/settings.py",
    ".github/workflows/**",
    ".github/actions/bounded-step/action.yml",
    ".github/actions/fleet-helper/action.yml", // The GO verifier test reads the action.
    "rust-toolchain.toml",
    ".gitignore",
    // Maintained documentation is checked against the live CLI and workflow.
    "README.md",
    "docs/ci-gate.md",
    "docs/specs/TRAIN-SELECTION-MODEL.tree.tsv", // pg-train-model pins the protocol write set.
    "docs/contract/keeper-contract-v1-routes.md",
    "docs/operations/spawner-card-routing.md",
    "docs/operations/spawner-disk-admission.md",
    "docs/spawner-operations.md",
    // Rust routing fixtures compare these checked-in policy and registry inputs.
    "catalog/ai-registry.json",
    "catalog/ai-registry.schema.json",
    "catalog/review-leg-limits.json", // worker-core embeds review scope and runtime limits.
    "deploy/omniroute/clients/litellm/config.yaml",
    "deploy/omniroute/combos.json",
    "deploy/omniroute/README.md", // The central cutover fixture checks the operations guide.
    "src/plangraph/config/improve_protected_paths.json",
    "docs/schemas/**",
    "docs/specs/TRAIN-SELECTION-MODEL.tree.tsv", // The train-selection protocol fixture reads the planned inputs.
    "docs/flow-watchdog.md",
    "docs/native-codex-writer.md",
    "docs/operations/spawner-routing-algorithm.md",
    "docs/site-config.md", // rust/plangraph-cli/tests/site_config.rs parses its example.
    "docs/placement-rules.md",
    "docs/rust-hooks.md",
    "docs/spawner-reliability.md",
    "docs/workspace-resolver.md",
    "skills/batch-writer/SKILL.md", // The Claude writer launcher embeds the skill.
    "skills/batch-writer/references/procedures.md", // pg-policy verifies the trailer procedure.
    "skills/review/SKILL.md",       // Native writer review composition fixture.
    "skills/structured-memory/SKILL.md", // og-memory pins the skill text (tests/skill.rs).
    "tools/hooks/install_hooks.sh", // The lesson Stop hook tests its installer.
    "tools/seat_record.py",         // Native review seat binding fixture.
    "tools/sync-openhands-profiles.py", // The OpenHands profile tests invoke the sync entry point.
    "tools/merge_batch_build.py",   // Landing journal and merge-policy fixtures.
    "tools/merge_batch_plan.py",    // Rust part-entry replay invokes the planner.
    "tools/pgtest.py", // Process and database helpers loaded by the preflight fixtures.
    "tools/affected_tests.py", // Part-entry planning and execution use the affected test tool.
    "skills/router-core/SKILL.md",
    "changelog.d/FLEET-WINDOW-CATALOG.md",
    "changelog.d/MCP-SPAWNER-PROJECT-SERVER.md",
    "changelog.d/PLACEMENT-RULES-AUDIT.md",
    "changelog.d/SPAWNER-RL12-B1.md",
    "deploy/systemd/plangraph-agents-view.service",
    "deploy/systemd/plangraph-agents-view.timer",
    "docs/setup.md",
    "setup/manifest.toml",
    "setup/placement-rules.schema.toml",
    "src/plangraph/web/agents_schema.json",
    "src/plangraph/config/prompt_transport_v1.json",
    "docs/operations/ci-runners.example.toml",
    "src/plangraph/spawner/**",
    "src/plangraph/keeper/__init__.py",
    "src/plangraph/keeper/api.py",
    "src/plangraph/keeper/auth.py",
    "src/plangraph/keeper/context_sources.py",
    "src/plangraph/keeper/db.py",
    "src/plangraph/keeper/evidence.py",
    "src/plangraph/keeper/evidence_decisions.py",
    "src/plangraph/keeper/evidence_types.py",
    "src/plangraph/keeper/store.py",
    "src/plangraph/keeper/store_create.py",
    "src/plangraph/keeper/store_input.py",
    "src/plangraph/keeper/store_runs.py",
    "src/plangraph/keeper/store_tiers.py",
    "src/plangraph/keeper/store_waiver.py",
    "src/plangraph/keeper/evidence_spawner.py",
    "src/plangraph/routing_support/leg_state.py",
    "src/plangraph/routing_support/leg_state_flag.py", // recorded_route_health reads the leg flag.
    "src/plangraph/routing_support/quota_snapshots.py", // recorded_route_health seeds provider state.
    "src/plangraph/fleet_bus/client.py", // round_replan_ports sends on the fleet bus.
    "src/plangraph/fleet_bus/contract.py", // round_replan_wire_tests sign bus posts.
    "tests/fixtures/doctor_sources.json",
    "tests/fixtures/files_read.json",
    "tests/fixtures/go_row_prefixes.json", // The GO verifier embeds the parser parity fixture.
    "src/plangraph/config/role_headers.json",
    "tests/fixtures/keeper_mcp_replies.json",
    "tests/fixtures/keeper_mcp_tools.json",
    "tests/fixtures/operator_turns/**", // rust/plangraph-cli/tests/operator_turns.rs reads the fixtures.
    "tests/conftest.py",
    // The Rust entry test exercises the remote prompt's shared pytest build fixture.
    "tests/_split_ci_environment.py",
    "tests/merge_batch_env.py",
    "tests/test_spawner_overflow.py",
    "tests/test_fleet_snapshot.py", // Fast-checks fixtures use this path to select the spawner prebuild.
    "tests/merge_batch_gh_stub.py",
    "tests/fixtures/redact_parity.json",
    "tests/fixtures/replan_slice_definition.json",
    "tests/fixtures/writer_docs_map.json",
    "tests/hooks/parity_payloads.json",
    "tools/apply_batch.py",
    "tools/apply_batch_atomic.py",
    "tools/apply_batch_transport.py",
    "tools/changelog_fold.py",
    "tools/check_changelog_docs.py",
    "tools/check_file_size.py",
    "tools/check_new_code_lang.py",
    ".mcp.json",
    "configuration/native_writer_efforts.json",
    "deploy/watchdog/watchdog.xml",
    "skills/batch-writer/references/procedures.md",
    "skills/plangraph-planning/references/task-contract.md",
    "src/plangraph/config/spawner-review-order.json",
    "src/plangraph/review/writer_brief.md",
    "tools/ci_select.py",
    "tools/claude_usage_policy.json",
    "tools/ci_commit_gate.py",
    "tools/check_push_gate.py",
    "tools/merge_batch_util.py",
    "tools/gate_wiring_check.py",
    "tools/split/**",
    "tools/hooks/pre-push",
    "tools/merge_batch.py",
    "tools/merge_batch_land.py",
    "tools/dell_ci_jobs.py",
    "tools/new_code_allowlist.txt",
    "tools/seat_verdict.py",
    "tools/preflight.py",
    "tools/preflight_private_scrub.py",
    "deploy/omniroute/lib/invoke-go-gate.ps1",
    "deploy/omniroute/clients/*.jsonc",
    "deploy/omniroute/clients/models.md",
    "deploy/omniroute/README.md", // The gateway cutover tests read the deployed contract.
    // Inputs for the pg-policy repository configuration tests.
    ".mcp.json",
    "skills/batch-writer/references/procedures.md",
];

/// Match explicit Rust inputs, including glob stars that span directory separators.
pub(super) fn contains(path: &str) -> bool {
    pg_worker_core::writer_docs_map::is_policy_path(path)
        || WORKER_INPUTS.contains(&path)
        || RUST_INPUTS.iter().any(|pattern| {
            if let Some(prefix) = pattern.strip_suffix("/**") {
                path.strip_prefix(prefix)
                    .is_some_and(|tail| tail.starts_with('/'))
            } else if let Some((prefix, suffix)) = pattern.split_once('*') {
                path.strip_prefix(prefix)
                    .is_some_and(|tail| tail.ends_with(suffix))
            } else {
                path == *pattern
            }
        })
        || (path.starts_with("deploy/") && crate::deploy_manifest::scan::is_unit_name(path))
}
