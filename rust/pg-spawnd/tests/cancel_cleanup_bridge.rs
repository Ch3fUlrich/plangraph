#[path = "../../test_support/python.rs"]
mod test_python;

/// The local task becomes terminal when no cleanup owner can be confirmed.
#[test]
fn cleanup_probe_failures_cannot_prevent_recorded_cancellation() {
    let mut python = test_python::command();
    let spawner =
        test_python::cargo_binary("pg-spawnd").expect("pg-spawnd built for its bridge test");
    python.env("PLANGRAPH_LIFECYCLE_PUBLISHER", spawner);
    let fixture = tempfile::tempdir().unwrap();
    let output = python
        .current_dir(fixture.path())
        .args([
            "-c",
            r#"
import asyncio
import subprocess
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch
from plangraph import fleet_snapshot
from plangraph.spawner.cancel_recorded import cancel_recorded

async def cancel(failure, job_status, mark):
    run_id = 'run-fixture'
    path = Path('run.json')
    marker = path.with_name('cancelled')
    marker.unlink(missing_ok=True)
    if mark:
        marker.touch()
    finished = []
    probe_finished = asyncio.Event()
    loop = asyncio.get_running_loop()
    async def owner():
        await probe_finished.wait()
        finished.append(True)

    task = asyncio.create_task(owner())
    saved = []
    job = SimpleNamespace(status=job_status, survivors=[])
    async def cancel_job(_):
        pass
    service = SimpleNamespace(
        state=Path.cwd(),
        result=lambda *args, **kwargs: {'status': 'running', 'job_id': 'job',
            'role': 'review', 'review_checkout': 'fixture'},
        runner=SimpleNamespace(jobs={'job': job}, cancel=cancel_job), tasks={run_id: task},
        _save=saved.append, _path=lambda _: path)
    run = subprocess.run
    def probe(argv, **kwargs):
        if 'review-cleanup-owner' not in argv:
            return run(argv, **kwargs)
        if failure is not None:
            raise failure
        result = run(argv, **kwargs)
        if result.returncode == 0 and result.stdout.strip() == b'true':
            loop.call_soon_threadsafe(probe_finished.set)
        return result
    with patch.object(fleet_snapshot, '_projection_binary', return_value='pg-spawnd'), \
         patch.object(subprocess, 'run', probe):
        record = await asyncio.wait_for(cancel_recorded(service, run_id), timeout=2)
    assert saved == [record] and record['status'] == 'cancelled'
    assert task.cancelled() == (failure is not None or not mark)
    assert bool(finished) == (mark and failure is None)

async def main():
    for error in [FileNotFoundError('missing'), subprocess.TimeoutExpired('fixture', 30)]:
        await cancel(error, 'completed', False)
    await cancel(None, 'completed', False)
    await cancel(None, 'completed', True)

asyncio.run(main())
"#,
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
