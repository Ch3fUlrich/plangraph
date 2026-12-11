//! Replay recorded provider and host model health through the production adapters.
#[path = "../../test_support/python.rs"]
mod test_python;

fn replay(case: &str) {
    let state = tempfile::tempdir().unwrap();
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let output = test_python::command()
        .current_dir(&root)
        .env("XDG_CONFIG_HOME", state.path().join("config"))
        .env("XDG_STATE_HOME", state.path())
        .env("PLANGRAPH_OMNIROUTE_LEG_STATE", "1")
        .env_remove("PLANGRAPH_ROUTE_POLICY")
        .env_remove("QUOTA_SNAPSHOT_DB")
        .args(["-c", REPLAY, case])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{case}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn stale_health_excludes_the_leg_from_review_and_research() {
    replay("route");
}

#[test]
fn native_launch_refuses_a_leg_whose_recorded_provider_is_down() {
    replay("provider_inactive");
}

#[test]
fn native_launch_refuses_a_leg_missing_from_the_host_record() {
    replay("not_listed");
}

#[test]
fn native_launch_refuses_explicitly_stale_health() {
    replay("stale");
}

const REPLAY: &str = r#"
import os
import socket
import sys
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

from plangraph.planner.legs import DEFAULT_LEGS
from plangraph.routing_support import leg_state, quota_snapshots
from plangraph.routing_support.leg_state_flag import default_reader
from plangraph.spawner import launch_spec
from plangraph.spawner.launch_spec import LaunchRefused, build
from plangraph.spawner.service import SpawnService

case = sys.argv[1]
state = Path(os.environ['XDG_STATE_HOME'])
leg = next(leg for leg in DEFAULT_LEGS if leg.id == 'opencode-go-deepseek-v4-flash')
provider = 'opencode-go'
store = leg_state.LegStateStore(state / 'recorded-legs.sqlite')
store.record_probe_pass(leg.model, 'recorded-probe')
healthy = quota_snapshots.ProviderState(provider, True, '', '')
stale = quota_snapshots.ProviderState(provider, True, '', '', stale=True)
inactive = quota_snapshots.ProviderState(provider, False, 'inactive', '')
snapshot = {provider: healthy}
listed = [leg.model]
card = {'estimate_tokens': 1000}

with (
    patch.object(socket.socket, 'connect', side_effect=AssertionError('network access')),
    patch.object(leg_state, '_default_store', return_value=store),
    # The adapter probes the leg's launch listener; the replay proves health, not the network.
    patch.object(leg_state, 'tcp_gateway_probe', return_value=True),
    patch.object(leg_state.LegAdapter, 'standalone_models', return_value=listed),
    patch.object(quota_snapshots, 'from_env', return_value=SimpleNamespace(snapshot=lambda: snapshot)),
    patch.object(quota_snapshots, 'fetch_snapshot_rows', return_value=[]),
    patch.object(launch_spec.context_pack, 'annotate',
                 side_effect=AssertionError('dead leg reached launch preparation')),
):
    service = SpawnService(SimpleNamespace(), state=state)
    service.client_probe = lambda name: name in ('opencode', 'agy')
    roles = ('review', 'research')
    plans = {role: service.route(card, role=role, writer_families=('claude',))
             for role in roles}
    for role, plan in plans.items():
        assert leg.id in {candidate.id for candidate in plan.legs}, (role, plan.to_dict())

    snapshot[provider] = inactive if case == 'provider_inactive' else stale
    if case == 'not_listed':
        snapshot[provider] = healthy
        listed.clear()
    default_reader.cache_clear()

    if case == 'route':
        service = SpawnService(SimpleNamespace(), state=state)
        service.client_probe = lambda name: name in ('opencode', 'agy')
        for role in roles:
            plan = service.route(card, role=role, writer_families=('claude',))
            assert plan.first_leg and leg.id not in {candidate.id for candidate in plan.legs}, (
                role, [candidate.id for candidate in plan.legs])
            assert any(row['leg'] == leg.id and row['reason'] == 'stale'
                       for row in plan.skipped), (role, plan.skipped)
            assert leg.id not in {seat.id for seat in plan.review_seats}, plan.review_seats
    else:
        for role, plan in plans.items():
            planned = next(candidate for candidate in plan.legs if candidate.id == leg.id)
            try:
                build(dict(state=str(state), cwd=str(state), role=role, dry_run=False,
                           leg={'id': planned.id, 'harness': planned.harness}, card=card,
                           prompt='run the card', writer_families=['claude'],
                           run_id='run-' + 'a' * 32, job_id='fixture'))
            except LaunchRefused as exc:
                assert exc.kind == 'leg_unavailable' and exc.reason == f'leg {case}: {leg.id}', (
                    role, exc.kind, exc.reason)
            else:
                raise AssertionError(f'{role}: {case} passed native launch admission')
        assert not (state / 'launch').exists(), 'refusal created launch scratch'
"#;
