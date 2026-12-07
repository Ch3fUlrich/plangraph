"""A host with a data drive points every launcher at it by one setting (LE-DELL-DISK-EMERGENCY-SIXTH-TARGET-ON-ROOT)."""
import asyncio
import errno
import json
import os
from contextvars import ContextVar
from pathlib import Path
import subprocess
import sys
import time
from threading import Event
from types import SimpleNamespace

import pytest

from plangraph.spawner import host_ready as h
from plangraph.spawner import host_ready_source as source


@pytest.fixture(autouse=True)
def isolated_cargo_lease_target(tmp_path, monkeypatch, isolated_build_cache):
    """Keep the spawner lease and any child Cargo environment in this test's directory."""
    target = str(tmp_path / 'cargo-target')
    monkeypatch.setenv('PLANGRAPH_CARGO_TARGET_DIR', target)
    monkeypatch.setenv('CARGO_TARGET_DIR', target)


@pytest.mark.real_build_probe   # the central assertion is the probe's answer; the fixed placement would answer it itself
def test_spawner_resolves_the_configured_target_and_never_creates_the_home_cache(tmp_path, monkeypatch):
    home, data = tmp_path / "home", tmp_path / "data" / "cargo-target"
    home.mkdir()
    monkeypatch.setenv("HOME", str(home))
    monkeypatch.setenv("PLANGRAPH_CARGO_TARGET_DIR", str(data))
    assert h.shared_cargo_target() == data
    env = h.cargo_child_env({"PATH": "/usr/bin"})
    assert env["CARGO_TARGET_DIR"] == str(data)
    if sys.platform.startswith("linux"):
        lease = h.cargo_lease()
        lease.close()
        assert (tmp_path / "data" / "cargo-target.plangraph-lock").exists()
    assert not (home / ".cache").exists()


@pytest.mark.real_build_probe
def test_unset_setting_keeps_the_default_under_home(tmp_path, monkeypatch):
    monkeypatch.setenv("HOME", str(tmp_path))
    monkeypatch.delenv("PLANGRAPH_CARGO_TARGET_DIR", raising=False)
    assert h.shared_cargo_target() == tmp_path / ".cache/plangraph/cargo-target"


@pytest.mark.real_build_probe
@pytest.mark.parametrize("value", ["~/data/target", "/mnt/data/cargo"])
def test_home_expansion_and_absolute_values(tmp_path, monkeypatch, value):
    monkeypatch.setenv("HOME", str(tmp_path))
    monkeypatch.setenv("PLANGRAPH_CARGO_TARGET_DIR", value)
    expected = tmp_path / "data/target" if value.startswith("~") else __import__("pathlib").Path(value)
    assert h.shared_cargo_target() == expected


@pytest.mark.parametrize(('args', 'minimum', 'maximum'), [
    ('wait=0.2', 0.2, 1.0),
    ('', 5.0, 6.0),
])
def test_cross_process_cargo_lease_deadline(tmp_path, args, minimum, maximum):
    target = tmp_path / 'target'
    env = dict(os.environ, PLANGRAPH_CARGO_TARGET_DIR=str(target), CARGO_TARGET_DIR=str(target),
               PYTHONPATH=str(Path(h.__file__).resolve().parents[2]))
    holder = 'from plangraph.spawner.host_ready import cargo_lease\n'
    holder += 'with cargo_lease(exclusive=True):\n print("ready", flush=True)\n input()'
    waiter = f"""
import json, time
from plangraph.spawner.host_ready import cargo_lease
started = time.monotonic()
try:
    with cargo_lease({args}):
        raise AssertionError("busy lock admitted")
except OSError as exc:
    print(json.dumps(dict(elapsed=time.monotonic() - started, **exc.evidence)))
"""
    with subprocess.Popen([sys.executable, '-c', holder], env=env, text=True,
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE) as process:
        try:
            # A separate read thread also bounds holder startup on Windows.
            from concurrent.futures import ThreadPoolExecutor
            with ThreadPoolExecutor() as executor:
                ready = executor.submit(process.stdout.readline)
                try:
                    assert ready.result(timeout=5).strip() == 'ready'
                except BaseException:
                    process.kill()
                    raise
            out = subprocess.check_output([sys.executable, '-c', waiter], env=env,
                                          text=True, timeout=maximum + 0.5)
            evidence = json.loads(out)
            assert minimum - 0.001 <= evidence['elapsed'] <= maximum, evidence
            assert evidence['code'] == 'cargo_lease_timeout'
            assert evidence['wait_budget_ms'] == round(minimum * 1000)
            assert evidence['contention_observed'] is True
            lock = target.with_name(target.name + '.plangraph-lock')
            assert Path(evidence['lock_path']) == lock.resolve()
            if os.name == 'posix':
                assert evidence['lock_identity'] == dict(device=lock.stat().st_dev, inode=lock.stat().st_ino)
            assert process.poll() is None
        finally:
            if process.poll() is None:
                process.communicate('\n', timeout=5)
    with h._cargo_lease_for(target, wait=0):
        pass


def test_shared_readers_and_ancestor_aliases_use_one_lock(tmp_path, monkeypatch, build_probe_argv):
    real = tmp_path / 'real'
    real.mkdir()
    alias = tmp_path / 'alias'
    try:
        alias.symlink_to(real, target_is_directory=True)
    except OSError as exc:
        if os.name == 'nt' and exc.winerror == 1314:  # symlink privilege is optional on Windows
            pytest.skip('Windows symlink privilege unavailable')
        raise
    target = real / 'target'
    configured = alias / 'target'
    monkeypatch.setenv('PLANGRAPH_CARGO_TARGET_DIR', str(configured))
    assert h.cargo_child_env({})['CARGO_TARGET_DIR'] == str(h.shared_cargo_target()) == str(configured)
    # Both readers asked the build-target probe; the fixed placement answered each.
    assert [argv[1:3] for argv in build_probe_argv] == [('host', 'build-target')] * 2
    with h._cargo_lease_for(target), h.cargo_lease():
        with pytest.raises(OSError) as blocked:
            h._cargo_lease_for(target, exclusive=True)
        assert not isinstance(blocked.value, h.CargoLeaseTimeout)
    with h._cargo_lease_for(target, exclusive=True):
        with pytest.raises(h.CargoLeaseTimeout) as failure:
            h.cargo_lease(wait=0)
        assert failure.value.evidence['lock_path'] == str(target.with_suffix('.plangraph-lock').resolve())
        assert failure.value.evidence['contention_observed']
    target.mkdir()
    leaf = tmp_path / 'leaf'
    leaf.symlink_to(target, target_is_directory=True)
    with pytest.raises(OSError, match='Cargo target leaf must be a plain directory'):
        h._cargo_lease_for(leaf)


def test_reclaim_locks_its_target_and_preserves_other_readers(tmp_path, monkeypatch):
    configured, other, checkout = (tmp_path / name for name in ('configured', 'other', 'checkout'))
    for path in (other, checkout):
        path.mkdir()
    monkeypatch.setenv('PLANGRAPH_CARGO_TARGET_DIR', str(configured))
    with h.cargo_lease():
        with h._cargo_lease_for(other):
            with pytest.raises(OSError):
                h.reclaim_cargo_target(other, 0, checkout, wait=0)
            assert other.is_dir()
        h.reclaim_cargo_target(other, 0, checkout, wait=0)
    assert not other.exists()


def test_non_contention_error_retains_its_os_cause(tmp_path):
    target = tmp_path / 'target'
    # Opening a directory as a lock fails before any OS lock attempt.
    target.with_suffix('.plangraph-lock').mkdir()
    with pytest.raises(OSError) as failure:
        h._cargo_lease_for(target)
    assert not isinstance(failure.value, h.CargoLeaseTimeout)
    assert failure.value.errno in (errno.EISDIR, errno.EACCES)


@pytest.mark.parametrize(('wait', 'deadline', 'budget', 'attempted'), [
    (None, None, 5.0, True),
    (None, 100.23, 0.23, True),
    (0, None, 0, True),
    (0, 100.0, 0, False),
])
def test_lease_deadline_clips_every_attempt_and_pause(tmp_path, monkeypatch, wait, deadline, budget, attempted):
    from plangraph.spawner import probe_cleanup
    now = 100.0
    calls, pauses = [], []

    def pause(seconds):
        nonlocal now
        pauses.append(seconds)
        now += seconds

    def busy(path, exclusive):
        calls.append(now)
        return None, BlockingIOError(errno.EAGAIN, 'busy'), 'unavailable'

    clock = SimpleNamespace(monotonic=lambda: now)
    monkeypatch.setattr(h, 'time', clock)
    monkeypatch.setattr(probe_cleanup, 'time', clock)
    monkeypatch.setattr(probe_cleanup, 'Event', lambda: SimpleNamespace(is_set=lambda: False, wait=pause))
    monkeypatch.setattr(h, '_try_cargo_lock', busy)
    with pytest.raises(h.CargoLeaseTimeout) as failure:
        h._cargo_lease_for(tmp_path / 'target', wait=wait, deadline=deadline)
    assert bool(calls) is attempted
    assert all(at < 100 + budget for at in calls[1:])
    assert all(0 < seconds <= 0.1 for seconds in pauses)
    assert sum(pauses) == pytest.approx(budget)
    assert failure.value.evidence['wait_budget_ms'] == round(budget * 1000)
    assert failure.value.evidence['contention_observed'] is attempted
    assert failure.value.evidence['lock_identity'] == 'unavailable'


@pytest.mark.parametrize('before_transfer', [False, True])
def test_cancelled_async_acquisition_closes_handle(tmp_path, monkeypatch, before_transfer):
    from plangraph.spawner import probe_cleanup

    target = tmp_path / 'target'
    acquired, release = Event(), Event()
    real_lease = h.cargo_lease
    handles = []
    monkeypatch.setenv('PLANGRAPH_CARGO_TARGET_DIR', str(target))

    def acquire():
        lease = real_lease()
        handles.append(lease)
        acquired.set()
        if not before_transfer:
            assert release.wait(timeout=2)
        return lease

    async def exercise():
        owner = asyncio.create_task(probe_cleanup.acquire_cargo_lease())
        assert await asyncio.to_thread(acquired.wait, 2)
        if before_transfer:
            # The wait wrapper suspends after the worker has returned
            # but before its owner resumes with the handle.
            await ready.wait()
        owner.cancel()
        with pytest.raises(asyncio.CancelledError):
            await owner
        release.set()

    async def wrapped():
        nonlocal ready
        ready = asyncio.Event()
        if before_transfer:
            wait = asyncio.wait

            async def hold_delivery(tasks, **kwargs):
                await wait(tasks, **kwargs)
                ready.set()
                await asyncio.Future()

            monkeypatch.setattr(probe_cleanup.asyncio, 'wait', hold_delivery)
        await asyncio.wait_for(exercise(), 3)

    ready = None
    monkeypatch.setattr(h, 'cargo_lease', acquire)
    asyncio.run(wrapped())
    assert handles[0].closed
    with real_lease(exclusive=True):
        pass


def test_async_lease_deadline_includes_executor_queueing(tmp_path, monkeypatch):
    from concurrent.futures import ThreadPoolExecutor
    from plangraph.spawner import probe_cleanup

    monkeypatch.setattr(probe_cleanup, 'SHARED_WAIT_S', 0.025)
    monkeypatch.setattr(h, 'SHARED_WAIT_S', 0.025)
    monkeypatch.setenv('PLANGRAPH_CARGO_TARGET_DIR', str(tmp_path / 'target'))
    release = Event()

    async def exercise():
        loop = asyncio.get_running_loop()
        loop.set_default_executor(ThreadPoolExecutor(max_workers=1))
        occupied = loop.run_in_executor(None, release.wait)
        try:
            with pytest.raises(h.CargoLeaseTimeout) as failure:
                await asyncio.wait_for(probe_cleanup.acquire_cargo_lease(), timeout=0.5)
            assert failure.value.evidence['wait_budget_ms'] == 25
            assert not failure.value.evidence['contention_observed']
        finally:
            release.set()
            await occupied

    asyncio.run(exercise())
    assert not (tmp_path / 'target.plangraph-lock').exists()


def test_late_async_lease_delivery_retains_lock_identity(tmp_path, monkeypatch):
    from plangraph.spawner import probe_cleanup

    target = tmp_path / 'target'
    lock = target.with_suffix('.plangraph-lock')
    wait = asyncio.wait
    now = 100.0

    async def deliver_late(tasks, **kwargs):
        nonlocal now
        result = await wait(tasks, **kwargs)
        now += probe_cleanup.SHARED_WAIT_S + 0.1
        return result

    monkeypatch.setattr(probe_cleanup, 'time', SimpleNamespace(monotonic=lambda: now))
    monkeypatch.setattr(asyncio, 'wait', deliver_late)
    with pytest.raises(h.CargoLeaseTimeout) as failure:
        asyncio.run(probe_cleanup.acquire_cargo_lease(target))
    evidence = failure.value.evidence
    assert not evidence['contention_observed']
    assert Path(evidence['lock_path']) == lock.resolve()
    if os.name == 'posix':
        stat = lock.stat()
        assert evidence['lock_identity'] == dict(device=stat.st_dev, inode=stat.st_ino)
    assert {'lock_identity', 'lock_path'}.isdisjoint(failure.value.public())
    with h._cargo_lease_for(target, exclusive=True):
        pass

def mounted_placement(mount):
    stat = mount.stat()
    return dict(schema=1, primary=str(mount / 'plangraph/cargo-target'), mount=str(mount),
                device=stat.st_dev, inode=stat.st_ino, free_bytes=30 << 30,
                total_bytes=100 << 30, samples=[], skipped=[dict(mount='/mnt/offline', reason='work mount unavailable')])


@pytest.mark.skipif(os.name == 'nt', reason='fixture uses a symlink to an executable')
def test_cargo_checks_use_bridge_from_their_leased_slot(tmp_path, monkeypatch):
    from plangraph import fleet_snapshot

    expected = tmp_path / 'pg-spawnd'
    expected.symlink_to(sys.executable)
    monkeypatch.setenv('CARGO_MANIFEST_DIR', str(tmp_path / 'checkout/rust/pg-spawnd'))
    monkeypatch.setenv('PG_JAIL_BIN', str(tmp_path / 'pg-jail'))
    monkeypatch.setattr(fleet_snapshot, '_projection_binary', lambda: '/fixture/installed/pg-spawnd')
    assert source.build_target_binary() == str(expected)
    expected.unlink()
    assert source.build_target_binary() == '/fixture/installed/pg-spawnd'


@pytest.mark.skipif(not sys.platform.startswith('linux'), reason='mounted targets use Linux descriptors')
@pytest.mark.parametrize('reclaim', [False, True])
@pytest.mark.parametrize('replacement', ['directory', 'symlink'])
def test_lost_pin_refuses_before_any_lease_or_reclaim(tmp_path, monkeypatch, reclaim, replacement):
    mount = tmp_path / 'mount'
    mount.mkdir()
    pin = mounted_placement(mount)
    mount.rename(tmp_path / 'previous')
    outside = tmp_path / 'outside'
    outside.mkdir()
    if replacement == 'directory':
        mount.mkdir()
    else:
        mount.symlink_to(outside, target_is_directory=True)
    reason = f'disk_low: pinned work mount unavailable: {mount}'
    def bridge(*_, **__):
        return SimpleNamespace(returncode=2, stdout='', stderr=reason + '\n')
    monkeypatch.setattr(source, 'build_target_binary', lambda: 'fixture-spawnd', raising=False)
    monkeypatch.setattr(source.subprocess, 'run', bridge)
    monkeypatch.setattr(h, 'CARGO_BUILD', ContextVar('fixture_cargo_build', default=pin))
    monkeypatch.setattr(h, 'prune_cli_tests', lambda *_: pytest.fail('pruned on lost mount'))
    target = Path(pin['primary'])
    with pytest.raises(OSError) as error:
        if reclaim:
            h.reclaim_cargo_target(target, 0, tmp_path / 'checkout', wait=0)
        else:
            h._cargo_lease_for(target).close()
    assert str(error.value) == reason
    assert not (mount / 'plangraph').exists()
    assert list(outside.iterdir()) == []


@pytest.mark.skipif(not sys.platform.startswith('linux'), reason='mounted targets use Linux descriptors')
def test_rust_placement_keeps_named_skips_and_leases_supplied_target(tmp_path, monkeypatch):
    mount = tmp_path / 'mount disk'
    mount.mkdir()
    pin = mounted_placement(mount)
    replies = []
    def bridge(argv, **kwargs):
        replies.append(argv)
        assert kwargs['timeout'] > 0
        return SimpleNamespace(returncode=0, stdout=json.dumps(pin) + '\n', stderr='')
    monkeypatch.setattr(source, 'build_target_binary', lambda: 'fixture-spawnd')
    monkeypatch.setattr(source.subprocess, 'run', bridge)
    assert h.cargo_build()['skipped'] == pin['skipped']
    monkeypatch.setattr(h, 'CARGO_BUILD', ContextVar('fixture_cargo_build', default=pin))
    target = mount / 'plangraph/cargo-target-pool/slot-1'
    target.mkdir(parents=True)
    with h._cargo_lease_for(target, exclusive=True, wait=0) as holder:
        with pytest.raises(h.CargoLeaseTimeout) as busy:
            h._cargo_lease_for(target, wait=0)
        locked = os.fstat(holder.fileno())
        assert busy.value.evidence['lock_identity'] == dict(device=locked.st_dev, inode=locked.st_ino)
    h.reclaim_cargo_target(target, 0, tmp_path / 'checkout', wait=0)
    assert not target.exists()
    assert (target.parent / 'slot-1.plangraph-lock').is_file()
    assert not (target.parent.parent / 'cargo-target.plangraph-lock').exists()
    assert replies[0][-1] == 'build-target' and all(cmd[-1] == '--pin' for cmd in replies[1:])
