import faulthandler
import hashlib
import json
import math
import os
import signal
import selectors
import subprocess
import sys
import tempfile
import threading
import time
import uuid
from pathlib import Path
from contextlib import contextmanager, nullcontext
import pytest

# Tests patch time.monotonic and time.sleep process-wide; a deadline is shared with the watchdog
# process, which reads the real clock, so every deadline here uses the clock bound at import.
_MONOTONIC = time.monotonic
_SLEEP = time.sleep


def python_test_env(env=None):
    """Return the repo interpreter and environment for a Python test subprocess."""
    root = Path(__file__).resolve().parents[1]
    env = dict(os.environ if env is None else env)
    venv = env.pop('VIRTUAL_ENV', None)
    env.pop('PYTHONHOME', None)
    bin_dir, executable = ('Scripts', 'python.exe') if os.name == 'nt' else ('bin', 'python')
    active_bin = Path(venv) / bin_dir if venv else None
    path = [entry for entry in env.get('PATH', os.defpath).split(os.pathsep)
            if Path(entry).is_absolute() and Path(entry) != active_bin
            and not (Path(entry).parent / 'pyvenv.cfg').is_file()]
    repo_venv = root / '.venv'
    interpreter = repo_venv / bin_dir / executable
    if interpreter.is_file():
        path.insert(0, str(interpreter.parent))
        env['VIRTUAL_ENV'] = str(repo_venv)
    else:
        # Keep the same Python version pytest runs, without the caller's venv.
        interpreter = Path(sys._base_executable)
    env['PATH'] = os.pathsep.join(path)
    env['PYTHONPATH'] = str(root / 'src')
    return str(interpreter), env


@contextmanager
def git_config_guard(root, registry_roots=None):
    """Watch shared/worktree config bytes without invoking Git on the checkout."""
    def snapshot():
        entry = Path(root) / '.git'
        metadata = entry
        if entry.is_file():
            metadata = (Path(root) / entry.read_text().removeprefix('gitdir:').strip()).resolve()
        common = metadata
        if (metadata / 'commondir').is_file():
            common = (metadata / (metadata / 'commondir').read_text().strip()).resolve()
        configs = tuple((str(path), path.read_bytes() if path.exists() else None)
                        for path in (common / 'config', metadata / 'config.worktree'))
        # The registry is what supplies `git worktree list`; read metadata directly.
        paths = [common / 'HEAD'] if registry_roots is None else []
        for entry in sorted((common / 'worktrees').glob('*')):
            if registry_roots is not None:
                try:
                    target = Path((entry / 'gitdir').read_text().strip()).resolve()
                except FileNotFoundError:
                    continue  # another session may remove its registration during this scan
                if not any(target.is_relative_to(Path(root).resolve()) for root in registry_roots):
                    continue
            paths.extend(entry / name for name in ('gitdir', 'HEAD', 'locked'))
        registry = tuple((str(path), path.read_bytes() if path.exists() else None) for path in paths)
        return configs, registry
    before = snapshot()
    try:
        yield
    finally:
        after = snapshot()
        if after[0] != before[0]:
            raise AssertionError('repository .git/config changed during pytest session')
        if after[1] != before[1]:
            raise AssertionError('repository worktree registry changed during pytest session')


def _test_environment(root, env):
    """Detach test subprocesses from every Git-advertised repository binding."""
    local = set(subprocess.check_output(
        ['git', 'rev-parse', '--local-env-vars'], cwd=root, env=env,
        text=True, stderr=subprocess.DEVNULL, timeout=30).upper().splitlines())
    local.update({'GIT_PREFIX', 'GIT_NAMESPACE', 'GIT_CEILING_DIRECTORIES',
                  'GIT_DISCOVERY_ACROSS_FILESYSTEM'})
    return {key: value for key, value in env.items()
            if key.upper() not in local and not key.upper().startswith('GIT_CONFIG')}


def _clear_inherited_git_environment():
    clean = _test_environment(tempfile.gettempdir(), dict(os.environ))
    for key in set(os.environ) - clean.keys():
        del os.environ[key]
    os.environ['GIT_CONFIG_GLOBAL'] = os.devnull
    os.environ['GIT_CONFIG_NOSYSTEM'] = '1'


@pytest.hookimpl(tryfirst=True)
def pytest_sessionstart(session):
    # Collection can import fixtures that invoke Git before session fixtures run.
    _clear_inherited_git_environment()


@pytest.fixture(scope='session', autouse=True)
def detached_git_environment():
    _clear_inherited_git_environment()


@pytest.fixture(scope='session', autouse=True)
def isolated_git_session(tmp_path_factory, detached_git_environment):
    config = tmp_path_factory.mktemp('git-session') / 'global.gitconfig'
    config.touch(mode=0o600)
    patch = pytest.MonkeyPatch()
    patch.setenv('GIT_CONFIG_GLOBAL', str(config))
    patch.setenv('GIT_CONFIG_NOSYSTEM', '1')
    try:
        with git_config_guard(Path(__file__).resolve().parents[1], (tmp_path_factory.getbasetemp(),)):
            yield
    finally:
        patch.undo()


@pytest.fixture
def config_guard():
    return git_config_guard



def shard_items(items, shard):
    try:
        index, count = map(int, shard.split('/'))
        if not 0 <= index < count:
            raise ValueError
    except (ValueError, AttributeError):
        raise pytest.UsageError('PYTEST_SHARD must be INDEX/COUNT with 0 <= INDEX < COUNT') from None
    def key(item):
        group = item.get_closest_marker('xdist_group')
        return str(group.kwargs.get('name', group.args[0] if group.args else 'default')) if group else item.nodeid

    if duration_file := os.environ.get('PYTEST_SHARD_DURATIONS_FILE'):
        # Imported here so a conftest that copies only this function still resolves it.
        from _split_ci_environment import _weighted_shard
        return _weighted_shard(items, key, index, count, duration_file)
    return [item for item in items
            if int.from_bytes(hashlib.sha256(key(item).encode()).digest()[:8], 'big') % count == index]


def _ci_nodeid(nodeid):
    # xdist's loadgroup adds an @group suffix after the normal test ID.
    suffix = nodeid.rfind('@')
    return nodeid[:suffix] if suffix > max(nodeid.rfind(']'), nodeid.rfind('::')) else nodeid


def _weighted_shard(items, key, index, count, duration_file):
    try:
        durations = json.loads(Path(duration_file).read_text(encoding='utf-8'))
        if not isinstance(durations, dict) or any(
            type(seconds) not in (int, float) or not math.isfinite(seconds) or seconds < 0
            for seconds in durations.values()
        ):
            raise ValueError('expected a JSON object mapping test IDs to nonnegative seconds')
    except (OSError, ValueError, OverflowError) as exc:
        raise pytest.UsageError(f'PYTEST_SHARD_DURATIONS_FILE: {exc}') from exc

    weights = {}
    for item in items:
        group = key(item)
        weights[group] = weights.get(group, 0) + max(durations.get(_ci_nodeid(item.nodeid), 1), 0.001)
    loads = [0] * count
    buckets = {}
    for group in sorted(weights, key=lambda group: (-weights[group], group)):
        bucket = min(range(count), key=loads.__getitem__)
        buckets[group] = bucket
        loads[bucket] += weights[group]
    return [item for item in items if buckets[key(item)] == index]


@pytest.fixture
def shard_selector():
    return shard_items


def quarantine_items(items, ledger, mode, now):
    """Select blocking or quarantined tests as of a shared UTC run timestamp.

    Mode `xfail` keeps every test and marks the active quarantined ones non-strict xfail:
    they run and report, but their failure cannot fail the run."""
    from datetime import datetime, timedelta

    if mode not in ('blocking', 'quarantine', 'xfail'):
        raise pytest.UsageError('PYTEST_QUARANTINE_MODE must be blocking, quarantine or xfail')
    try:
        entries = json.loads(ledger.read_text(encoding='utf-8'))
        if not isinstance(entries, dict) or now.utcoffset() != timedelta():
            raise ValueError('expected a test ID mapping and a UTC run timestamp')
        active = {}
        for nodeid, entry in entries.items():
            owner = entry['owner']
            starts = datetime.fromisoformat(entry['starts'])
            expires = datetime.fromisoformat(entry['expires'])
            if (not isinstance(owner, str) or not owner.startswith('plangraph:') or
                not owner.removeprefix('plangraph:').strip() or
                starts.utcoffset() != timedelta() or expires.utcoffset() != timedelta() or
                not timedelta() < expires - starts <= timedelta(hours=48)):
                raise ValueError(f'invalid owner or quarantine window for {nodeid}')
            if starts <= now < expires:
                active[nodeid] = owner
    except (OSError, TypeError, KeyError, ValueError, OverflowError) as exc:
        raise pytest.UsageError(f'PYTEST_QUARANTINE_FILE: {exc}') from exc
    matched = {}
    selected = []
    for item in items:
        nodeid = _ci_nodeid(item.nodeid)
        owner = active.get(nodeid)
        if owner:
            matched[nodeid] = owner
            if mode == 'xfail':
                item.add_marker(pytest.mark.xfail(strict=False, reason=f'QUARANTINED owner={owner}'))
        if mode == 'xfail' or bool(owner) == (mode == 'quarantine'):
            selected.append(item)
    return selected, matched


def pytest_terminal_summary(terminalreporter, exitstatus):
    """Publish complete, canonical setup/call/teardown timings for this shard."""
    destination = os.environ.get('PYTEST_SHARD_DURATIONS_OUT')
    if not destination or exitstatus != pytest.ExitCode.OK:
        return
    durations = {}
    for reports in terminalreporter.stats.values():
        for report in reports:
            if isinstance(report, pytest.TestReport):
                nodeid = _ci_nodeid(report.nodeid)
                durations[nodeid] = durations.get(nodeid, 0) + report.duration
    target = Path(destination)
    fd, name = tempfile.mkstemp(dir=target.parent)
    temporary = Path(name)
    try:
        with os.fdopen(fd, 'w', encoding='utf-8') as stream:
            json.dump(durations, stream, sort_keys=True)
            stream.write('\n')
        temporary.replace(target)
    finally:
        temporary.unlink(missing_ok=True)


# Per-test timeout: a hang fails by test name instead of eating the CI job timeout.
DEFAULT_TEST_TIMEOUT = 300.0
# Faulthandler dumps every thread even when the interpreter cannot deliver SIGALRM.
# On Linux the watchdog terminates the worker after test-owned children are stopped.
TIMEOUT_BACKSTOP_GRACE = 60.0
_ARMED = {}
#: Directory where timeouts are recorded outside the report text (tools/affected_tests.py sets
#: it): `timeouts-<pid>` lists each timed-out node id, `armed-<pid>` names the phase running now
#: and `backstop-<pid>` receives the faulthandler dump, so a non-empty dump names its test.
TIMEOUT_DIR_ENV = 'PYTEST_TIMEOUT_DIR'
_BACKSTOP = {}
# The host fixture scrubs credential variable names. This ID labels child ownership.
_CHILD_ID_ENV = 'PLANGRAPH_TEST_DEADLINE_ID'
_WATCHDOG = None
_HARD_REPORTS = None
_EXTERNAL_RECORDS = False
_HARD_DUMP_GRACE = 0.2
_GETPID = os.getpid


class _TestTimeout(pytest.fail.Exception):
    pass


def _hard_report(nodeid, directory):
    key = hashlib.sha256(nodeid.encode()).hexdigest()
    return Path(directory, f'hung-{key}')


@pytest.hookimpl(specname='pytest_configure')
def pytest_deadline_configure(config):
    global _HARD_REPORTS, _EXTERNAL_RECORDS
    if not sys.platform.startswith('linux'):
        return
    if hasattr(config, 'workerinput'):
        _HARD_REPORTS, _EXTERNAL_RECORDS = config.workerinput['test_deadline_records']
    elif directory := os.environ.get(TIMEOUT_DIR_ENV):
        _HARD_REPORTS, _EXTERNAL_RECORDS = directory, True
    else:
        directory = tempfile.TemporaryDirectory(prefix='pytest-deadlines-')
        config.add_cleanup(directory.cleanup)
        _HARD_REPORTS, _EXTERNAL_RECORDS = directory.name, False


@pytest.hookimpl(optionalhook=True)
def pytest_configure_node(node):
    node.workerinput['test_deadline_records'] = (_HARD_REPORTS, _EXTERNAL_RECORDS)


def _start_watchdog(config):
    global _WATCHDOG
    capture = config.pluginmanager.getplugin('capturemanager')
    with capture.global_and_fixture_disabled() if capture else nullcontext():
        process = subprocess.Popen(
            [sys.executable, str(Path(__file__).resolve()), '--deadline-watchdog', str(_GETPID())],
            stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, bufsize=0)
    _WATCHDOG = process.stdin

    def stop():
        global _WATCHDOG
        _WATCHDOG = None
        process.stdin.close()
        try:
            process.wait(timeout=2)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()

    config.add_cleanup(stop)


def _owned_children(proc_kill, worker, started, token, excluded):
    table = proc_kill._scan()
    needle = f'{_CHILD_ID_ENV}={token}'.encode()
    roots = set()
    for pid, entry in table.items():
        if pid in excluded or entry[0] == 'Z':
            continue
        if entry[1] == worker and entry[4] > started:
            roots.add(pid)
        elif entry[4] >= started:
            try:
                # A reparented process must have inherited this item's unique token.
                if needle in Path(f'/proc/{pid}/environ').read_bytes().split(b'\0'):
                    roots.add(pid)
            except OSError:
                pass
    return {pid: table[pid][4] for pid in proc_kill.descendants(table, roots)
            if pid not in excluded and table[pid][0] != 'Z'}


def _clean_children(worker, started, token, watchdog):
    from plangraph.spawner import proc_kill

    stopped = {}
    deadline = _MONOTONIC() + 0.5
    try:
        while True:
            members = _owned_children(proc_kill, worker, started, token, {worker, watchdog})
            new = dict(members.items() - stopped.items())
            stopped.update(new)
            proc_kill.kill_identities(new, signum=signal.SIGSTOP)
            if not new and all(
                (entry := proc_kill._stat(pid)) is None or entry[4] != born or entry[0] in 'TtZX'
                for pid, born in stopped.items()
            ):
                break
            if _MONOTONIC() >= deadline:
                break
            _SLEEP(0.01)
    finally:
        proc_kill.kill_identities(stopped)
    deadline = _MONOTONIC() + 0.5
    while alive := {pid for pid, born in stopped.items() if proc_kill.alive(pid, born)}:
        if _MONOTONIC() >= deadline:
            raise proc_kill.KillIncomplete(alive)
        _SLEEP(0.01)


def _deadline_watchdog(worker):
    # The watchdog survives a worker blocked in native code or with SIGALRM masked.
    sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'src'))
    from plangraph.spawner import proc_kill

    identity = proc_kill._stat(worker)
    if identity is None or worker != os.getppid():
        return
    event = None
    pending = b''
    with selectors.DefaultSelector() as selector:
        selector.register(sys.stdin, selectors.EVENT_READ)
        while True:
            wait = None if event is None else max(0, event[0] - _MONOTONIC())
            if not selector.select(wait):
                break
            chunk = os.read(sys.stdin.fileno(), 65536)
            if not chunk:
                return
            lines = (pending + chunk).split(b'\n')
            pending = lines.pop()
            if lines:
                event = json.loads(lines[-1])
    _, nodeid, phase, started, token, directory, external, dump = event
    if not proc_kill.alive(worker, identity[4]):
        return
    message = f'HUNG {nodeid} ({phase})'
    try:
        proc_kill.kill_identities({worker: identity[4]}, signum=signal.SIGSTOP)
        try:
            _clean_children(worker, started, token, os.getpid())
        except (OSError, proc_kill.KillIncomplete) as exc:
            message += f'\nTEST-TIMEOUT cleanup: {exc}'
        _hard_report(nodeid, directory).write_text(message, encoding='utf-8')
        print(message, file=sys.stderr, flush=True)
        if not external:
            print(Path(dump).read_text(encoding='utf-8', errors='replace'), file=sys.stderr, flush=True)
    finally:
        proc_kill.kill_identities({worker: identity[4]})


@pytest.hookimpl(wrapper=True, tryfirst=True)
def pytest_runtest_protocol(item):
    if not sys.platform.startswith('linux') or phase_timeout_seconds(item) == 0:
        return (yield)
    if _WATCHDOG is None:
        _start_watchdog(item.config)
    token = uuid.uuid4().hex
    previous = os.environ.get(_CHILD_ID_ENV)
    os.environ[_CHILD_ID_ENV] = token
    item._deadline_child = (int(time.clock_gettime(time.CLOCK_BOOTTIME) * os.sysconf('SC_CLK_TCK')), token)
    try:
        return (yield)
    finally:
        if previous is None:
            os.environ.pop(_CHILD_ID_ENV, None)
        else:
            os.environ[_CHILD_ID_ENV] = previous


@pytest.hookimpl(wrapper=True, tryfirst=True)
def pytest_runtest_makereport(item, call):
    report = yield
    if call.excinfo is not None and call.excinfo.errisinstance(_TestTimeout):
        report.outcome = 'failed'
        report.__dict__.pop('wasxfail', None)
    return report


# Bound at import: a test may patch Path.write_text, Path.open or os.open for its own
# phases, and its monkeypatch is undone only after the harness arms the teardown phase.
_OS_OPEN, _OS_WRITE, _OS_CLOSE = os.open, os.write, os.close


def _write_record(path, text):
    """Write a timeout record with the os calls bound at import, whatever the test patched."""
    fd = _OS_OPEN(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    try:
        _OS_WRITE(fd, text.encode('utf-8'))
    finally:
        _OS_CLOSE(fd)


def _timeout_record(kind):
    directory = os.environ.get(TIMEOUT_DIR_ENV)
    return Path(directory, f'{kind}-{os.getpid()}') if directory else None


def _backstop_stream():
    """Where the faulthandler dump goes: this process's backstop file, else stderr."""
    path = _timeout_record('backstop')
    if path is None and _HARD_REPORTS is not None:
        path = Path(_HARD_REPORTS, f'backstop-{os.getpid()}')
    if path is None:
        return sys.stderr
    if _BACKSTOP.get('path') != path:
        _BACKSTOP.update(path=path, stream=open(path, 'w', encoding='utf-8'))
    return _BACKSTOP['stream']


def phase_timeout_seconds(item, environ=os.environ):
    """Budget of each setup, call and teardown phase: `@pytest.mark.timeout(seconds)`, else
    `PYTEST_TEST_TIMEOUT`, else 300 s; 0 turns the timeout off."""
    marker = item.get_closest_marker('timeout')
    if marker is not None and len(marker.args) != 1:
        raise pytest.UsageError(f'{item.nodeid}: timeout marker requires one budget in seconds')
    raw = marker.args[0] if marker else environ.get('PYTEST_TEST_TIMEOUT', DEFAULT_TEST_TIMEOUT)
    try:
        seconds = float(raw)
    except (TypeError, ValueError):
        seconds = math.nan
    if not 0 <= seconds < math.inf:
        raise pytest.UsageError(f'test timeout of {item.nodeid}: {raw!r} is not a number of seconds')
    if marker and (seconds == 0 or seconds > DEFAULT_TEST_TIMEOUT):
        reason = marker.kwargs.get('reason')
        if not isinstance(reason, str) or not reason.strip():
            raise pytest.UsageError(f'{item.nodeid}: timeout exemption requires a nonempty reason')
    return seconds


def _signal_timer():
    return hasattr(signal, 'setitimer') and threading.current_thread() is threading.main_thread()


def _on_timeout(signum, frame):
    deadline = _ARMED.get('deadline')
    # A SIGALRM the test sends itself before the deadline is not this timer's.
    if deadline is None or _MONOTONIC() < deadline - 0.05:
        return
    if record := _timeout_record('timeouts'):
        with open(record, 'a', encoding='utf-8') as stream:
            stream.write(_ARMED['nodeid'] + '\n')
    nodeid, phase, seconds = (_ARMED[k] for k in ('nodeid', 'when', 'seconds'))
    message = f'HUNG {_ci_nodeid(nodeid)} ({phase})\nTEST-TIMEOUT {nodeid} ({phase}) exceeded {seconds:g}s'
    if child := _ARMED.get('child'):
        # Stop the backstop once SIGALRM has reached pytest, including during cleanup.
        _cancel_backstop()
        from plangraph.spawner.proc_kill import KillIncomplete
        try:
            _clean_children(_GETPID(), *child, None)
        except (OSError, KillIncomplete) as exc:
            message += f'\nTEST-TIMEOUT cleanup: {exc}'
    raise _TestTimeout(message)


def _arm(seconds):
    _ARMED['deadline'] = _MONOTONIC() + seconds
    if armed := _timeout_record('armed'):
        _write_record(armed, _ARMED['nodeid'])
    grace = float(os.environ.get('PYTEST_TIMEOUT_BACKSTOP_GRACE', TIMEOUT_BACKSTOP_GRACE))
    stream = _backstop_stream()
    child = _ARMED.get('child')
    if child:
        stream.seek(0)
        stream.truncate()
        event = (_ARMED['deadline'] + grace + _HARD_DUMP_GRACE, _ci_nodeid(_ARMED['nodeid']), _ARMED['when'],
                 *child, _HARD_REPORTS, _EXTERNAL_RECORDS, stream.name)
        _WATCHDOG.write(json.dumps(event).encode() + b'\n')
    faulthandler.dump_traceback_later(seconds + grace, exit=not child, file=stream)
    if _signal_timer():
        signal.signal(signal.SIGALRM, _on_timeout)
        signal.setitimer(signal.ITIMER_REAL, max(0.001, _ARMED['deadline'] - _MONOTONIC()))


def _cancel_backstop():
    faulthandler.cancel_dump_traceback_later()
    if _WATCHDOG is not None:
        _WATCHDOG.write(b'null\n')


@contextmanager
def phase_timeout(item, when):
    """Fail the running phase with `TEST-TIMEOUT <nodeid>` once its budget is spent."""
    seconds = phase_timeout_seconds(item)
    if not seconds:
        yield
        return
    uses_signal = _signal_timer()
    previous = signal.getsignal(signal.SIGALRM) if uses_signal else None
    _ARMED.update(nodeid=item.nodeid, when=when, seconds=seconds,
                  child=getattr(item, '_deadline_child', None))
    try:
        _arm(seconds)
        yield
    finally:
        _ARMED.clear()
        _cancel_backstop()
        if armed := _timeout_record('armed'):
            _write_record(armed, '')
        if uses_signal:
            signal.setitimer(signal.ITIMER_REAL, 0)
            signal.signal(signal.SIGALRM, signal.SIG_DFL if previous is None else previous)


@contextmanager
def timeout_extended(seconds):
    """Give a slow step (a cold cargo build) its own budget; its time does not count against
    the running test. Outside an armed test phase this does nothing."""
    deadline = _ARMED.get('deadline')
    if deadline is None:
        yield
        return
    remaining = max(deadline - _MONOTONIC(), 1.0)
    _ARMED['seconds'] = max(seconds, remaining)
    _arm(_ARMED['seconds'])
    try:
        yield
    finally:
        if _ARMED:
            _ARMED['seconds'] = remaining
            _arm(remaining)


@pytest.hookimpl(wrapper=True)
def pytest_runtest_setup(item):
    if _HARD_REPORTS and _hard_report(_ci_nodeid(item.nodeid), _HARD_REPORTS).exists():
        # loadgroup can requeue the whole unit after a crash, including the failed item.
        pytest.skip('already reported HUNG after its worker exited')
    with phase_timeout(item, 'setup'):
        return (yield)


@pytest.hookimpl(wrapper=True)
def pytest_runtest_call(item):
    with phase_timeout(item, 'call'):
        return (yield)


@pytest.hookimpl(wrapper=True)
def pytest_runtest_teardown(item):
    with phase_timeout(item, 'teardown'):
        return (yield)


if __name__ == '__main__' and sys.argv[1:2] == ['--deadline-watchdog']:
    _deadline_watchdog(int(sys.argv[2]))
