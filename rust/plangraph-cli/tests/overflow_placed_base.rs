#[path = "../../test_support/python.rs"]
mod test_python;

/// A failed or timed-out fallback helper refuses the host before starting a writer.
#[test]
fn fallback_helper_errors_are_checkout_refusals() {
    let output = test_python::command()
        .env_remove("PLANGRAPH_BIN")
        .args([
            "-c",
            r#"
import subprocess
from unittest.mock import patch
from plangraph.spawner import overflow

host = {'ssh': 'fixture', 'repo': '/fixture/repo', 'spawner_src': '/fixture/src', 'registry': True}
for error in (subprocess.CalledProcessError(2, 'plangraph'),
              subprocess.TimeoutExpired('plangraph', 10),
              FileNotFoundError('plangraph')):
    calls = []
    def run(args, **kwargs):
        calls.append(args)
        if args[:2] == ['plangraph', 'overflow-fallback-placement']:
            raise error
        if args[0] == 'ssh':
            return subprocess.CompletedProcess(args, 0, '/fixture/staging')
        raise AssertionError(args)

    with (patch.object(overflow, 'target_checkout', return_value=host['repo']),
          patch.object(overflow, 'native_placement', return_value=None),
          patch.object(subprocess, 'run', run)):
        try:
            overflow.remote_spawn('fixture', host, {'repo': '/fixture/source'},
                                  'fixture', [], automatic=True, checkout_head='a' * 40)
        except overflow.RemoteRefusal as exc:
            assert 'could not prepare the checkout commits' in str(exc), exc
        else:
            raise AssertionError('the writer was not refused')
    assert [call[0] for call in calls] == ['ssh', 'plangraph', 'ssh'], calls
"#,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

/// Exercise both remote spawn paths that have a checkout head without a transfer ref.
#[test]
fn remote_spawn_pins_the_checkout_head_without_a_placement_ref() {
    let mut python = test_python::command();
    assert!(test_python::use_cargo_binary(&mut python, "plangraph"));
    let output = python
        .args(["-c", PINNED_CHECKOUT])
        .env("PLANGRAPH_BIN", env!("CARGO_BIN_EXE_plangraph"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A missing launch binary is an OS error, handled as a per-host refusal by the caller.
#[test]
fn missing_placed_base_binary_is_a_host_refusal() {
    let fixture = tempfile::tempdir().unwrap();
    let mut python = test_python::command();
    pg_worker_core::git_test_support::configure(&mut python, fixture.path());
    let result = python
        .env("PATH", fixture.path())
        .env_remove("PLANGRAPH_BIN")
        .args(["-c", PINNED_CHECKOUT])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(!result.status.success(), "{result:?}");
    assert!(
        stderr.contains("FileNotFoundError:") && stderr.contains("pg-spawnd"),
        "{stderr}"
    );
    assert!(!stderr.contains("RuntimeError:"), "{stderr}");
}

const PINNED_CHECKOUT: &str = r#"
import json
import shlex
import subprocess
from unittest.mock import patch
from plangraph.spawner import overflow, prompt_input

head = 'a' * 40
ref = overflow.PLACEMENT_BRANCHES + 'b' * 32
host = {'ssh': 'fixture-ssh', 'repo': '/fixture/repo', 'spawner_src': '/fixture/src'}
run = subprocess.run

for diff, placement, expected in [
    ({'repo': '/fixture/source', 'base': 'c' * 40, 'head': head}, None, head),
    (None, None, head),
    (None, {'ref': ref, 'sha': head, 'staged': None}, ref),
]:
    def transport(argv, **kwargs):
        if argv[0] == 'scp':
            return subprocess.CompletedProcess(argv, 0, '')
        if argv[0] != 'ssh':
            return run(argv, **kwargs)
        command = argv[-1]
        if command == 'mktemp -d':
            return subprocess.CompletedProcess(argv, 0, '/fixture/staging')
        markers = [word for word in shlex.split(command) if word.startswith('PLANGRAPH_RECEIPT_')]
        if markers:
            assert f'PLANGRAPH_PLACED_BASE={expected}' in command, command
            receipt = json.dumps({'run_id': 'run-fixture', 'status': 'running'})
            return subprocess.CompletedProcess(argv, 0, '\n'.join((markers[0], receipt, markers[1])))
        return subprocess.CompletedProcess(argv, 0, head)

    card = {'repo': '/fixture/source', **({'diff_ref': diff} if diff else {})}
    with patch('shutil.which', return_value=None), \
         patch.object(overflow, 'native_placement', return_value=placement), \
         patch.object(prompt_input, 'review_transfer_steps', return_value=([], [])), \
         patch.object(prompt_input, 'placement_transfer_steps', return_value=([], [])), \
         patch.object(subprocess, 'run', transport):
        result = overflow.remote_spawn('fixture-host', host, card, 'fixture', [],
                                       automatic=True, checkout_head=head)
        assert result['status'] == 'running', result
"#;

/// Ship and recover an exact writer checkout through a disposable worker repository.
#[cfg(unix)]
#[test]
fn registered_writer_checkout_round_trips_the_pinned_commit() {
    use std::path::Path;

    fn git(root: &Path, args: &[&str]) {
        let result = pg_worker_core::git_test_support::command(root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
    }

    for case in [
        "clean",
        "fallback",
        "dirty",
        "dirty-local",
        "switch-closed",
        "worker-refuses",
    ] {
        let fixture = tempfile::tempdir().unwrap();
        git(fixture.path(), &["init", "-q", "-b", "main", "origin"]);
        git(
            &fixture.path().join("origin"),
            &["commit", "-qm", "base", "--allow-empty"],
        );
        git(fixture.path(), &["clone", "-q", "origin", "worker"]);
        git(fixture.path(), &["clone", "-q", "origin", "source"]);
        git(
            &fixture.path().join("source"),
            &["commit", "-qm", "local", "--allow-empty"],
        );
        if case == "fallback" {
            git(
                &fixture.path().join("worker"),
                &["fetch", "-q", "../source", "HEAD"],
            );
        }
        git(
            &fixture.path().join("source"),
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                "../linked-work",
                "HEAD",
            ],
        );

        let mut python = test_python::command();
        assert!(test_python::use_cargo_binary(&mut python, "plangraph"));
        python.env(
            "PLANGRAPH_BIN",
            test_python::cargo_binary("plangraph").unwrap(),
        );
        pg_worker_core::git_test_support::configure(&mut python, fixture.path());
        let result = python
            .args(["-c", REGISTERED_CHECKOUT, case])
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{case}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
}

#[cfg(unix)]
const REGISTERED_CHECKOUT: &str = r#"
import asyncio
import json
import os
import shlex
import shutil
import subprocess
import sys
from contextlib import ExitStack, contextmanager
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, patch

from plangraph.routing_errors import SpawnRefused
from plangraph.spawner import git_guard, host_ready, overflow as o, seat_spawn

case = sys.argv[1]
tmp_path = Path.cwd()
worker = tmp_path / 'worker'
source = tmp_path / 'source'
work = tmp_path / 'linked-work'
stage = tmp_path / 'stage'
stage.mkdir()
real_run = subprocess.run
received, calls = {}, []

def _fixture_git(repo, *args):
    return real_run(['git', '-C', str(repo), *args], check=True,
                    capture_output=True, text=True).stdout.strip()

def bracket(command, receipt):
    markers = [word for word in shlex.split(command) if word.startswith('PLANGRAPH_RECEIPT_')]
    assert len(markers) == 2
    return '\n'.join([markers[0], receipt, markers[1], ''])

def transport(argv, **kwargs):
    if argv[0] == 'scp':
        for item in argv[2:-1]:
            path = Path(item)
            shutil.copy(path, stage / path.name)
            received[path.name] = path.read_bytes()
        return subprocess.CompletedProcess(argv, 0, '')
    if argv[0] != 'ssh':
        return real_run(argv, **kwargs)
    command = argv[-1]
    calls.append(command)
    if command == 'mktemp -d':
        return subprocess.CompletedProcess(argv, 0, str(stage) + '\n')
    if 'plangraph.spawner.cli' in command:
        receipt = bracket(command, '{"run_id":"run-r","status":"running"}')
        return subprocess.CompletedProcess(argv, 0, receipt)
    return real_run(['bash', '-c', command], cwd=tmp_path, capture_output=True, text=True)

@contextmanager
def refused():
    try:
        yield
    except SpawnRefused as exc:
        assert 'commit' in str(exc) and 'native-codex' in str(exc), exc
    else:
        raise AssertionError('dirty checkout was accepted')

sha = _fixture_git(work, 'rev-parse', 'HEAD')
host = dict(ssh='fixture', repo=str(worker), spawner_src='/fixture/src', registry=True,
            remote_placement=case != 'switch-closed', repos={'demo': str(worker)})
row = dict(ssh='fixture', ok=True, fresh=True, live_runs=0, mem_available_mb=6000,
           role_mb=2048, floor_mb=3000, run_root_ok=True, target_dir_ok=True)
config = dict(registry=True, hosts={'worker': host}, public_repos=[str(source)],
              public_repo_ids={'demo': str(source)})

with ExitStack() as patches:
    for name, replacement in {
        'registry_caps': lambda: {},
        'placement_config': lambda *_: config,
        'placement_policy': lambda *_: ('controller', case != 'dirty-local'),
        'local_limits': lambda *_: (2048, 3000),
        'swap_used_pct': lambda: 0,
        'ready_records': lambda *_: {'worker': dict(row)},
        'worker_host_refusal': lambda *_: None,
    }.items():
        patches.enter_context(patch.object(o, name, replacement))
    patches.enter_context(patch.object(seat_spawn, 'resources', return_value=(0, 16000)))
    patches.enter_context(patch.object(host_ready, 'local_disk_admission', return_value=(None, None)))
    patches.enter_context(patch.object(host_ready, 'worktree_disk_root', return_value=tmp_path / 'attempts'))
    if case == 'fallback':
        patches.enter_context(patch.object(o, 'native_placement', return_value=None))
    patches.enter_context(patch.object(subprocess, 'run', transport))
    service = SimpleNamespace(runner=SimpleNamespace())
    card = {'cwd': str(work)}
    options = {'role': 'implement', 'prompt': 'fixture'}
    if case == 'dirty':
        (work / 'untracked').touch()
        with refused():
            seat_spawn.admit(service, options, card=card)
        assert not calls
    elif case == 'dirty-local':
        # Nothing leaves the controller, so the edits stay where they are and the run starts there.
        (work / 'untracked').touch()
        assert seat_spawn.admit(service, options, card=card) is None
        assert not calls
    elif case in ('switch-closed', 'worker-refuses'):
        if case == 'worker-refuses':
            patches.enter_context(patch.object(o, 'remote_spawn', Mock(side_effect=o.RemoteRefusal('fixture transfer refused'))))
        assert seat_spawn.admit(service, options, card=card) is None
        assert not calls
        reason = 'disabled for this worker' if case == 'switch-closed' else 'fixture transfer refused'
        assert reason in options['_placement']['reason']
    else:
        result = seat_spawn.admit(service, options, card=card)
        assert result['placement']['host'] == 'worker'
        forwarded = json.loads(received['card.json'])
        assert 'cwd' not in forwarded
        assert forwarded['repo'] == str(worker)
        assert ('placement.bundle' in received) == (case == 'clean')
        assert _fixture_git(worker, 'rev-parse', forwarded['base_ref'] + '^{commit}') == sha
        assert any('--run-worktree' in call for call in calls)
        patches.enter_context(patch.dict(os.environ, PLANGRAPH_PLACED_BASE=forwarded['base_ref']))
        local = SimpleNamespace(state=tmp_path / 'state', _save=Mock(), runner=SimpleNamespace())
        record = {'run_id': 'run-fixture', 'cwd': str(worker)}
        attempt = asyncio.run(git_guard.prepare_worktree(local, record, forwarded, True))
        assert attempt['cwd'] != str(worker)
        assert _fixture_git(attempt['cwd'], 'rev-parse', 'HEAD') == sha
        _fixture_git(attempt['cwd'], 'commit', '--allow-empty', '-qm', 'worker result')
        head = _fixture_git(attempt['cwd'], 'rev-parse', 'HEAD')
        from plangraph.spawner.remote_ps import native_result
        bundle = tmp_path / 'result.bundle'
        branch = record['run_worktree']['branch']
        packed = subprocess.run(['git', '-C', str(worker), 'bundle', 'create', '-', f'refs/heads/{branch}'],
                                check=True, capture_output=True)
        bundle.write_bytes(packed.stdout)
        _fixture_git(work, 'fetch', '--', str(bundle), head)
        assert _fixture_git(work, 'rev-parse', 'FETCH_HEAD') == head
        terminal = dict(record, run_id='run-r', host='worker', role='implement',
                        status='completed', ended=1, completion={'head_sha': head})

        def ssh_receiver(argv, **kwargs):
            assert 'result run-r' in argv[-1]
            return SimpleNamespace(stdout=bracket(argv[-1], json.dumps(terminal)))

        patches.enter_context(patch.object(subprocess, 'run', ssh_receiver))
        refreshed = native_result(result)
        assert refreshed['head_sha'] == head
        assert shlex.split(refreshed['fetch_cmd'])[-1] == head
"#;

/// A registered placement without a transfer bundle still needs a worker ref.
#[test]
fn fallback_worker_ref_is_generated_only_for_registered_checkouts() {
    let run = |registry| {
        let output = std::process::Command::new(test_python::cargo_binary("plangraph").unwrap())
            .args([
                "overflow-fallback-placement",
                &"a".repeat(40),
                "refs/heads/placement/",
                registry,
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
    };
    assert!(run("False").is_null());
    let placement = run("True");
    assert_eq!(placement["sha"], "a".repeat(40));
    assert!(placement["staged"].is_null());
    let suffix = placement["ref"]
        .as_str()
        .unwrap()
        .strip_prefix("refs/heads/placement/")
        .unwrap();
    assert_eq!(suffix.len(), 32);
    assert!(suffix.bytes().all(|byte| byte.is_ascii_hexdigit()));
}
