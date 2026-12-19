#![cfg(unix)]
#[path = "common/binary.rs"]
mod binary;
#[path = "common/named_host_policy.rs"]
mod policy;
use policy::host_policy_cases;
use regex::Regex;
use std::collections::BTreeSet;

#[path = "../../test_support/python.rs"]
mod test_python;

fn placed_host_names<'a>(
    overflow: BTreeSet<&'a str>,
    native: BTreeSet<&'a str>,
) -> Result<BTreeSet<&'a str>, &'static str> {
    let mut scrubbed = BTreeSet::new();
    for (source, names) in [
        ("Python overflow", overflow),
        ("Rust native launch", native),
    ] {
        if !names.contains("PLANGRAPH_PLACED_HOST") {
            return Err(source);
        }
        // The per-transfer proofs have a separate lifecycle from host identity.
        scrubbed.extend(names.into_iter().filter(|name| {
            !matches!(
                *name,
                "PLANGRAPH_PLACED_BASE" | "PLANGRAPH_REVIEW_BUNDLE_INPUT"
            )
        }));
    }
    Ok(scrubbed)
}

#[test]
fn placed_host_sources_are_checked_and_transfer_proofs_are_exempt() {
    let overflow = BTreeSet::from(["PLANGRAPH_PLACED_HOST", "PLANGRAPH_PLACED_BASE"]);
    assert_eq!(
        placed_host_names(overflow.clone(), BTreeSet::new()).unwrap_err(),
        "Rust native launch"
    );
    let native = BTreeSet::from(["PLANGRAPH_PLACED_HOST", "PLANGRAPH_REVIEW_BUNDLE_INPUT"]);
    let names = placed_host_names(overflow, native).unwrap();
    assert_eq!(names, BTreeSet::from(["PLANGRAPH_PLACED_HOST"]));
}

/// Both launch paths publish host identity that the Python test entry points must scrub.
#[test]
fn placed_host_identity_is_scrubbed_by_both_test_entry_points() {
    let overflow = include_str!("../../../src/plangraph/spawner/overflow.py");
    let (_, envelope) = overflow.split_once("\n        env = dict(").unwrap();
    let (envelope, _) = envelope.split_once("\n        assignments = ").unwrap();
    let export = Regex::new(r#"\b(PLANGRAPH_[A-Z0-9_]+)(?:\s*=|['"]\]\s*=)"#).unwrap();
    let overflow: BTreeSet<_> = export
        .captures_iter(envelope)
        .map(|capture| capture.get(1).unwrap().as_str())
        .collect();
    let native = include_str!("../src/native_writer_review.rs");
    let (_, launch) = native.split_once("let review_command = ").unwrap();
    let (launch, _) = launch.split_once("if self.review_override").unwrap();
    let export = Regex::new(r#"\.env\(\s*"(PLANGRAPH_[A-Z0-9_]+)""#).unwrap();
    let native = export
        .captures_iter(launch)
        .map(|capture| capture.get(1).unwrap().as_str())
        .collect();
    let names = placed_host_names(overflow, native)
        .unwrap_or_else(|source| panic!("{source} does not export PLANGRAPH_PLACED_HOST"));

    let conftest = include_str!("../../../tests/conftest.py");
    let (_, fixture) = conftest.split_once("def hermetic_spawner_host(").unwrap();
    let (_, removals) = fixture.split_once("for name in (").unwrap();
    let (removals, _) = removals
        .split_once("):\n        monkeypatch.delenv(name, raising=False)")
        .unwrap();
    let quoted_name = Regex::new(r"'(PLANGRAPH_[A-Z0-9_]+)'").unwrap();
    let pytest_removals: BTreeSet<_> = quoted_name
        .captures_iter(removals)
        .map(|capture| capture.get(1).unwrap().as_str())
        .collect();
    let rust_command = test_python::command();
    let rust_removals: BTreeSet<_> = rust_command
        .get_envs()
        .filter(|(_, value)| value.is_none())
        .filter_map(|(key, _)| key.to_str())
        .collect();
    for (launcher, removals) in [
        ("pytest", pytest_removals),
        ("Rust test command", rust_removals),
    ] {
        let missing: Vec<_> = names.difference(&removals).copied().collect();
        assert!(
            missing.is_empty(),
            "{launcher} inherits placed host variables {missing:?}"
        );
    }
}

#[test]
fn named_host_policy_at_overflow_transport() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let work = tempfile::tempdir().unwrap();
    let output = test_python::command()
        .env_clear()
        .current_dir(work.path())
        .env("HOME", work.path())
        .env("PYTHONPATH", root.join("src"))
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env("PATH", std::env::join_paths(
            std::iter::once(std::path::PathBuf::from(binary::spawnd()).parent().unwrap().to_owned())
                .chain(std::env::split_paths("/usr/bin:/bin"))
        ).unwrap())
        .args(["-c", r#"
from pathlib import Path
from unittest.mock import patch
import json, os, shlex, subprocess, sys, tempfile
from plangraph.spawner import overflow

with tempfile.TemporaryDirectory() as directory:
    policy_path = Path(directory) / 'fleet-launch-policy.json'
    host = {'ssh': 'fixture-ssh', 'repo': '/fixture/repo', 'spawner_src': '/fixture/src'}
    real_run = subprocess.run
    commands = []
    def run(argv, **kwargs):
        if argv[0] == 'ssh':
            command = argv[-1]
            commands.append(command)
            if command == 'mktemp -d':
                return subprocess.CompletedProcess(argv, 0, '/fixture/staging')
            markers = [word for word in shlex.split(command) if word.startswith('PLANGRAPH_RECEIPT_')]
            if markers:
                assert 'PLANGRAPH_PLACED_HOST=fixture-host' in command
                assert '--leg fixture-leg' in command
                stdout = '\n'.join([markers[0], '{"run_id":"run-fixture","status":"running"}', markers[1]])
                return subprocess.CompletedProcess(argv, 0, stdout)
            return subprocess.CompletedProcess(argv, 0, '')
        if argv[0] == 'scp':
            return subprocess.CompletedProcess(argv, 0, '')
        return real_run(argv, **kwargs)
    with patch.dict(os.environ, {'FLEET_HOST_POLICY': str(policy_path),
                                 'PLANGRAPH_PLACED_HOST': 'fixture-host'}), patch.object(subprocess, 'run', run):
        for policy, accepted in json.loads(sys.argv[1]):
            policy_path.write_text(json.dumps(policy))
            commands.clear()
            try:
                reply = overflow.remote_spawn('fixture-host', host, {}, 'fixture', ['--leg', 'fixture-leg'])
            except overflow.RemoteRefusal as exc:
                assert not accepted and 'placement is on' in str(exc) and 'fixture-host' in str(exc), (policy, str(exc))
                assert not commands, commands
            else:
                assert accepted and reply['run_id'] == 'run-fixture', (policy, reply)
        policy_path.write_text('{"hosts":[{"name":"fixture-host"}]}')
        reply = overflow.remote_spawn('fixture-host', host, {}, 'fixture', ['--leg', 'fixture-leg'], automatic=True)
        assert reply['run_id'] == 'run-fixture', reply
"#,
            &serde_json::to_string(&host_policy_cases()).unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn run_entry_fixture(case: &str) {
    let native = binary::spawnd();
    let path = std::env::join_paths(
        std::iter::once(
            std::path::PathBuf::from(native)
                .parent()
                .unwrap()
                .to_owned(),
        )
        .chain(std::env::split_paths("/usr/bin:/bin")),
    )
    .unwrap();
    let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../src");
    let work = tempfile::tempdir().unwrap();
    let output = test_python::command()
        .env_clear()
        .current_dir(work.path())
        .env("HOME", work.path())
        .env("PATH", path)
        .env("PYTHONPATH", source)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .args(["-c", ENTRY_FIXTURE, binary::spawnd(), case])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn explicit_overflow_resolves_installed_binary() {
    run_entry_fixture("explicit");
}

#[test]
fn older_helper_refuses_explicit_overflow_and_keeps_automatic_transport() {
    run_entry_fixture("older");
}

#[test]
fn python_mcp_checks_named_host_policy_at_rpc_boundary() {
    run_entry_fixture("mcp");
}

#[test]
fn automatic_overflow_entry_points_retry_with_placement_on() {
    run_entry_fixture("automatic");
}

const ENTRY_FIXTURE: &str = r##"
import asyncio, io, json, os, shlex, subprocess, sys
from contextlib import ExitStack, redirect_stdout
from pathlib import Path
from unittest.mock import AsyncMock, patch
from plangraph.spawner import host_ready, overflow, seat_spawn
from plangraph.spawner.mcp import MCPSpawnerServer
from plangraph.spawner.service import SpawnService

root = Path.cwd()
binary, case = sys.argv[1:]
installed = root / '.local/bin/pg-spawnd'
installed.parent.mkdir(parents=True)
installed.symlink_to(binary)
policy = root / 'host-policy.json'
os.environ['FLEET_HOST_POLICY'] = str(policy)
names = ('fixture-first', 'fixture-second')
active = {'hosts': [{'name': name} for name in names]}
policy.write_text(json.dumps(active))
hosts = {name: dict(ssh=name, repo='/fixture/repo', spawner_src='/fixture/src') for name in names}
calls = []
real_run = subprocess.run
def transport(argv, **kwargs):
    if argv[0] == 'scp':
        return subprocess.CompletedProcess(argv, 0, '')
    if argv[0] != 'ssh':
        if Path(argv[0]).name == 'pg-spawnd':
            assert case != 'automatic' or argv[1:3] != ['host', 'check-spawn-host'], argv
        return real_run(argv, **kwargs)
    name, command = argv[-2:]
    if command == 'mktemp -d':
        calls.append(name)
        return subprocess.CompletedProcess(argv, int(name == names[0]), '/fixture/staging')
    markers = [word for word in shlex.split(command) if word.startswith('PLANGRAPH_RECEIPT_')]
    if markers:
        assert 'PLANGRAPH_PLACED_HOST=fixture-second' in command
        assert '--leg fixture-leg' in command
        receipt = json.dumps(dict(run_id='run-fixture', status='running'))
        return subprocess.CompletedProcess(argv, 0, '\n'.join([markers[0], receipt, markers[1]]))
    return subprocess.CompletedProcess(argv, 0, '')

def explicit():
    return overflow.remote_spawn(names[1], hosts[names[1]], {}, 'fixture', ['--leg', 'fixture-leg'])

def denied(message):
    try:
        explicit()
    except overflow.RemoteRefusal as exc:
        assert message in str(exc), str(exc)
    else:
        raise AssertionError('the transport accepted a denied target')
    assert not calls, calls

async def mcp():
    server = MCPSpawnerServer(state=root / 'mcp-state')
    send = AsyncMock(return_value={'status':'dry_run'})
    async def request(**fields):
        args = dict(card={'estimate_tokens':1000}, prompt='fixture', dry_run=True, **fields)
        return await server.handle_rpc_request(dict(jsonrpc='2.0', id=1, method='tools/call',
            params=dict(name='plangraph_agent_spawn', arguments=args)))
    with patch.object(server.service, 'spawn', send):
        for host, message in [(names[1], 'placement is on'), (False, 'nonempty string'), ('  ', 'nonempty string')]:
            reply = await request(host=host)
            assert message in reply.get('error', {}).get('message', ''), reply
        policy.write_text('{')
        reply = await request(host=names[1])
        assert 'host policy' in reply.get('error', {}).get('message', ''), reply
        send.assert_not_awaited()
        assert 'result' in await request()
        policy.write_text(json.dumps(dict(active, host_exceptions=[
            dict(host=names[1], decision='D-1', until='2999-01-01')])))
        assert 'result' in await request(host=names[1])
        assert send.await_count == 2

def automatic():
    # Keep both production retry loops and the transport implementation. Stub host resources
    # and SSH/SCP, so the first selected target fails before launch and the second succeeds.
    ready = {name: dict(ssh=name, ok=True, fresh=True, live_runs=0, mem_available_mb=9000-i,
                        role_mb=2048, floor_mb=3000) for i, name in enumerate(names)}
    match = {
        'registry_caps': lambda: {},
        'placement_config': lambda *_: {'hosts': hosts},
        'local_limits': lambda *_: (2048, 3000),
        'local_resources': lambda *_: (0, 1000),
        'ready_records': lambda *_: {name: row.copy() for name, row in ready.items()},
        'repos_public': lambda *_: True,
    }
    (root / 'card').write_text('{}')
    (root / 'prompt').write_text('fixture')
    with ExitStack() as stack:
        for name, value in match.items():
            stack.enter_context(patch.object(overflow, name, value))
        stack.enter_context(patch.object(seat_spawn, 'resources', lambda *_: (0, 1000)))
        stack.enter_context(patch.object(host_ready, 'local_disk_admission', return_value=(None, None)))
        stdout = stack.enter_context(redirect_stdout(io.StringIO()))
        assert overflow.main(['spawn', '--repo', str(root), '--card', str(root/'card'),
                              '--prompt', str(root/'prompt'), '--state', str(root/'state'),
                              '--leg', 'fixture-leg']) == 0
        assert json.loads(stdout.getvalue())['host'] == names[1]
        assert calls == list(names), calls
        calls.clear()
        record = seat_spawn.admit(SpawnService(state=root/'seat-state'),
                                  dict(prompt='fixture', leg='fixture-leg'), card={})
        assert record['host'] == names[1], record
        assert calls == list(names), calls

with patch.object(subprocess, 'run', transport):
    if case == 'mcp':
        asyncio.run(mcp())
    elif case == 'automatic':
        automatic()
    elif case == 'explicit':
        denied('placement is on')
        policy.write_text('{"hosts":[]}')
        assert explicit()['run_id'] == 'run-fixture'
        assert calls == [names[1]]
    else:
        policy.write_text('{"hosts":[]}')
        os.environ['PATH'] = str(installed.parent) + os.pathsep + os.environ['PATH']
        # Model the previous host command's exact usage response. Policy decisions stay
        # in Rust even when the local binary is too old to supply one.
        installed.unlink()
        installed.write_text("#!/bin/sh\necho 'Usage: pg-spawnd host <work-disk|post-run-cargo|wsl-cache-guard>' >&2\nexit 2\n")
        installed.chmod(0o700)
        denied('upgrade pg-spawnd')
        assert overflow.remote_spawn(names[1], hosts[names[1]], {}, 'fixture',
                                     ['--leg', 'fixture-leg'], automatic=True)['run_id'] == 'run-fixture'
"##;
