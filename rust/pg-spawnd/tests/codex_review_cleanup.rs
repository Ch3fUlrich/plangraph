//! Run the local Codex review launcher and reaper with a fake shell client.
#![cfg(target_os = "linux")]

#[path = "common/spawnd_env.rs"]
mod spawnd_env;
#[path = "../../test_support/python.rs"]
mod test_python;

#[test]
fn codex_review_reaps_hung_tests_before_discarding_its_checkout() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let fixture = tempfile::tempdir().unwrap();
    let unfenced = std::process::Command::new(spawnd_env::spawnd_binary())
        .args(["review-cleanup-owner", "review", "completed"])
        .arg(fixture.path().join("cancelled"))
        .output()
        .unwrap();
    assert!(unfenced.status.success(), "{unfenced:?}");
    assert_eq!(unfenced.stdout, b"false\n");
    let codex = fixture.path().join("codex");
    pg_worker_core::executable_test_support::write_executable(
        &codex,
        r#"#!/usr/bin/env python3
import json, os, pathlib, signal, socket, sys
if sys.argv[1:] == ['--version']:
    print('codex-cli fixture')
    sys.exit(0)
r, w = os.pipe()
pid = os.fork()
if pid == 0:
    os.close(r)
    os.setpgid(0, 0)
    signal.signal(signal.SIGINT, signal.SIG_IGN)
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
    os.write(w, b'1')
    os.close(w)
    while True:
        signal.pause()
os.close(w)
assert os.read(r, 1) == b'1'
os.close(r)
stat = pathlib.Path(f'/proc/{pid}/stat').read_text().rsplit(') ', 1)[1].split()
with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as peer:
    peer.connect(str(pathlib.Path(os.environ['CODEX_HOME']) / 'control.sock'))
    peer.sendall((json.dumps({'pid':pid,'start':stat[19],'checkout':os.getcwd()}) + '\n').encode())
    action = peer.makefile('rb').readline().strip()
if action in (b'exit', b'exit-cancel'):
    print('FILES READ: sample.txt\nTEST-GAMING: no - searched sample: 0 hits\nVERDICT: ACCEPT')
else:
    while True:
        signal.pause()
"#,
    );
    let output = test_python::command()
        .current_dir(&root)
        .env("PYTHONPATH", root.join("src"))
        .env("HOME", fixture.path())
        .env("XDG_CONFIG_HOME", fixture.path())
        .env("XDG_STATE_HOME", fixture.path())
        .env("CODEX_HOME", fixture.path())
        .env("FIXTURE_SPAWND", spawnd_env::spawnd_binary())
        .env_remove("PLANGRAPH_PLACED_HOST")
        .env_remove("PLANGRAPH_SPAWN_NOTIFY_CMD")
        .env_remove("PG_URL")
        .env_remove("PG_TOKEN_FILE")
        .arg("-c")
        .arg(REVIEW_FIXTURE)
        .arg(fixture.path())
        .arg(&codex)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

const REVIEW_FIXTURE: &str = r#"
import asyncio, json, os, pathlib, signal, subprocess, sys, tempfile, threading, time
from dataclasses import replace
from types import SimpleNamespace
from unittest.mock import patch
from plangraph.planner.legs import spawnable_legs
from plangraph.planner.routing import SpawnPlan
from plangraph.spawner import host_ready, overflow, proc_kill, resolver, run_watchdog, seat_spawn
from plangraph.spawner.prompt_input import checkout_env
from plangraph.spawner.runner import spawn_service

root = pathlib.Path(sys.argv[1])
os.environ['PLANGRAPH_CODEX_BIN'] = sys.argv[2]
os.environ['PLANGRAPH_SPAWN_WATCHDOG_INTERVAL'] = '.1'
source = root / 'source'
source.mkdir()
def git(*args):
    return subprocess.check_output(['git', '-C', source, '-c', 'user.name=Fixture', '-c',
        'user.email=fixture@example.invalid', *args], env=checkout_env(), text=True).strip()
git('init', '-qb', 'main')
git('commit', '--allow-empty', '-qm', 'base')
base = git('rev-parse', 'HEAD')
(source / 'sample.txt').write_text('fixture')
git('add', 'sample.txt')
git('commit', '-qm', 'head')
head = git('rev-parse', 'HEAD')
leg = replace(next(leg for leg in spawnable_legs() if leg.harness == 'codex'), roles=('review',), tool_mode='tools')

async def available(*args, **kwargs):
    return None

async def exercise(mode):
    service = spawn_service(state=root / mode)
    service.runner.default_cwd = str(source)
    card = {'review_workspace':True, 'repository_review_required':True, 'native_writer_run':'run-fixture',
        'diff_ref':{'repo':str(source), 'base':base, 'head':head}, 'max_min':10}
    ready = asyncio.get_running_loop().create_future()
    async def handshake(reader, writer):
        try:
            ready.set_result(json.loads(await reader.readline()))
            writer.write((mode + '\n').encode())
            await writer.drain()
        finally:
            writer.close()
            await writer.wait_closed()
    endpoint = root / 'control.sock'
    server = await asyncio.start_unix_server(handshake, path=endpoint)
    elapsed = 0
    clock = SimpleNamespace(time=lambda: time.time() + elapsed)
    child = None
    cleanup_started = asyncio.Event()
    cleanup_joined = asyncio.Event()
    owner_cancelled = asyncio.Event()
    release_cleanup = threading.Event()
    loop = asyncio.get_running_loop()
    original_cleanup = tempfile.TemporaryDirectory.cleanup
    original_cancel = service.runner.cancel
    original_run = subprocess.run

    def run(argv, **kwargs):
        if argv[:2] != ['plangraph', 'review-cleanup-owner']:
            return original_run(argv, **kwargs)
        result = original_run([os.environ['FIXTURE_SPAWND'], *argv[1:]], **kwargs)
        if result.returncode == 0:
            result.returncode = int(result.stdout.strip() != b'true')
        return result

    def cleanup(lease):
        if mode.endswith('cancel') and pathlib.Path(lease.name).is_relative_to(service.state):
            loop.call_soon_threadsafe(cleanup_started.set)
            assert release_cleanup.wait(30), 'fixture did not release checkout cleanup'
        original_cleanup(lease)

    async def cancel_job(job_id):
        result = await original_cancel(job_id)
        if mode.endswith('cancel'):
            await asyncio.wait_for(cleanup_started.wait(), 30)
        return result

    class CleanupTask:
        def __init__(self, owner):
            self.owner = owner
        def done(self):
            return self.owner.done()
        def cancel(self):
            owner_cancelled.set()
            return self.owner.cancel()
        def __await__(self):
            cleanup_joined.set()
            return self.owner.__await__()

    try:
        with patch.object(overflow, 'registry_caps', return_value={'hosts': []}), (
             patch.object(overflow, 'placement_config', return_value={'hosts': {}, 'public_repos': []})), (
             patch.object(seat_spawn, 'resources', return_value=(0,50000))), (
             patch.object(host_ready, 'local_disk_admission', return_value=(None,None))), (
             patch('plangraph.spawner.service.admit_base', return_value=True)), (
             patch('plangraph.fleet_snapshot._projection_binary', return_value=os.environ['FIXTURE_SPAWND'])), (
             patch.object(subprocess, 'run', run)), (
             patch.object(tempfile.TemporaryDirectory, 'cleanup', cleanup)), (
             patch.object(service.runner, 'cancel', side_effect=cancel_job)), (
             patch.object(resolver, 'host_skip_reason_async', side_effect=available)), (
             patch.object(run_watchdog, 'time', clock)):
            record = await service.spawn(card=card, prompt='review fixture', role='review',
                writer_families=('claude',), _plan=SpawnPlan((leg,), (), 'fixture', (), ()))
            assert record['status'] == 'running', record
            child = await asyncio.wait_for(ready, 30)
            checkout = pathlib.Path(child['checkout'])
            assert checkout != source and checkout.is_relative_to(service.state)
            if mode.startswith('timeout'):
                elapsed = 1200
            if mode.endswith('cancel'):
                if mode != 'cancel':
                    await asyncio.wait_for(cleanup_started.wait(), 30)
                service.tasks[record['run_id']] = CleanupTask(service.tasks[record['run_id']])
                request = asyncio.create_task(service.cancel(record['run_id']))
                await asyncio.wait_for(cleanup_joined.wait(), 30)
                assert not owner_cancelled.is_set(), 'cancel interrupted checkout cleanup'
                assert cleanup_started.is_set()
                assert not request.done(), 'cancel returned before checkout cleanup'
                release_cleanup.set()
                await asyncio.wait_for(request, 30)
            task = service.tasks[record['run_id']]
            await asyncio.wait_for(asyncio.gather(task, return_exceptions=True), 30)
            final = service.result(record['run_id'])
            expected = ('cancelled',) if mode.endswith('cancel') else {
                'exit': ('completed',), 'timeout': ('timeout','timed_out')}[mode]
            assert final['status'] in expected, (mode, final)
            assert not final.get('survivors'), (mode, final)
            assert not proc_kill.alive(child['pid'], int(child['start'])), (mode, child)
            assert not checkout.exists(), (mode, checkout)
    finally:
        release_cleanup.set()
        if child and proc_kill.alive(child['pid'], int(child['start'])):
            os.kill(child['pid'], signal.SIGKILL)
        server.close()
        await server.wait_closed()
        endpoint.unlink(missing_ok=True)

async def main():
    for mode in ('exit', 'timeout', 'cancel', 'exit-cancel', 'timeout-cancel'):
        await exercise(mode)

asyncio.run(main())
"#;
