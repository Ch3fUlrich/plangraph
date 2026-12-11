"""Make the ``src/`` layout importable without an install step.

With ``PG_KEEPER_BACKEND=postgres`` (the CI ``pytest-postgres`` job) the keeper runs on
Postgres, so tests that open the keeper's SQLite file directly cannot run and are
left out; the contract tests that read the SQLite file are deselected by name (the
frozen suite stays untouched).  Their coverage on Postgres: ``tests/test_keeper_http_events.py``
re-checks the chain over HTTP (head after each write == sha256(previous head + event)) plus
``admin verify``, and ``tests/test_keeper_pg_parity.py`` compares every (seq, hash) pair and the
head against SQLite through the adapter.
"""
import re
import hashlib
import atexit
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
from contextlib import contextmanager
from functools import cache
import pytest
from pathlib import Path
from _split_ci_environment import (git_config_guard, _test_environment, _clear_inherited_git_environment,
    pytest_sessionstart, pytest_terminal_summary, detached_git_environment, isolated_git_session, config_guard,
    pytest_runtest_setup, pytest_runtest_call, pytest_runtest_teardown, pytest_runtest_protocol,
    pytest_deadline_configure, pytest_configure_node, pytest_runtest_makereport,
    pytest_slowest_configure, pytest_runtest_logstart, pytest_runtest_logreport, pytest_slowest_sessionfinish)
from _stray_git_guard import no_git_outside_tmp_path, settings_root_ceiling, SharedTempCheck  # noqa: F401

# Initial nested conftests load before sessionstart and may invoke Git at import.
_clear_inherited_git_environment()

from pgtest_shm import _sweep_dead_pgtest_dirs


@pytest.fixture(scope="session")
def warm_powershell():
    """Warm each shim interpreter once per worker with a dedicated startup budget."""
    @cache
    def warm(interpreter):
        try:
            result = subprocess.run(
                [interpreter, "-NoProfile", "-NonInteractive", "-Command", "exit 0"],
                capture_output=True, text=True, timeout=120,
            )
        except subprocess.TimeoutExpired as error:
            return pytest.fail, f"PowerShell warm-up exceeded {error.timeout} seconds: {interpreter}"
        if result.returncode:
            return pytest.skip, f"PowerShell warm-up exited {result.returncode}: {result.stderr.strip()}"
        return None

    def require(interpreter):
        # A shell that never answers is a broken runner, not a missing one: fail with the limit named.
        if problem := warm(interpreter):
            problem[0](problem[1])
        return interpreter

    return require

_SRC = Path(__file__).resolve().parents[1] / "src"
# PYTHONPATH can already contain this path after another checkout.
if str(_SRC) in sys.path:
    sys.path.remove(str(_SRC))
sys.path.insert(0, str(_SRC))

_TOOLS = Path(__file__).resolve().parents[1] / "tools"

def _oom_worker_count(count, meminfo=Path('/proc/meminfo')):
    override = os.environ.get('PYTEST_XDIST_AUTO_NUM_WORKERS')
    try:
        count = min(count, max(1, int(override))) if override else count
    except ValueError:
        pass
    try:
        total = int(re.search(r'^MemTotal:\s+(\d+)', meminfo.read_text(), re.M)[1])
    except (OSError, TypeError, ValueError):
        return min(count, 4)  # Unknown capacity is not permission for unbounded workers.
    return max(1, min(count, 4, total // (1024 * 1024)))

@pytest.hookimpl(optionalhook=True)
def pytest_xdist_auto_num_workers(config):
    return _oom_worker_count(os.cpu_count() or 1)

@pytest.hookimpl(specname='pytest_configure')
def pytest_oom_configure(config):
    if sys.platform.startswith('linux'):
        from plangraph.spawner.proc_kill import raise_oom_score
        import warnings
        event = raise_oom_score()
        if event['event'] == 'oom_score_adj_denied':
            warnings.warn('oom_score_adj_denied: EACCES raising pytest worker to 500')
@pytest.fixture
def bounded_shutdown_cleanup(monkeypatch):
    """Finish cleanup before a mocked exit can close the database."""
    from plangraph.keeper import daemon
    real_run = daemon.run

    def run(*args, **kwargs):
        record_exit = os._exit  # the test has installed its recorder by now
        preexisting = set(threading.enumerate())

        def exit_and_join(code):
            # Real _exit never returns. Give this run's cleanup a five-second
            # join backstop before the recorder can permit conn.close().
            cleaners = [t for t in threading.enumerate()
                        if t not in preexisting and t.name == "keeper-shutdown"]
            for thread in cleaners:
                thread.join(timeout=5)
                assert not thread.is_alive(), "keeper shutdown did not finish"
            record_exit(code)

        with monkeypatch.context() as patch:
            patch.setattr(os, "_exit", exit_and_join)
            return real_run(*args, **kwargs)

    monkeypatch.setattr(daemon, "run", run)
    yield
@pytest.fixture
def keeper_thread_guard():
    from _keeper_threads import guard_new_threads
    return guard_new_threads
@pytest.fixture(autouse=True)
def no_leaked_keeper_threads(request, no_leaked_keeper_fixture_threads):
    """Test-body starts stay test-owned; fixture starts follow their own scope."""
    from _keeper_threads import thread_scope
    no_leaked_keeper_fixture_threads(request.node)
    with thread_scope(request):
        yield

@pytest.fixture(scope="session", autouse=True)
def no_leaked_keeper_fixture_threads(request):
    import _keeper_threads as guard
    # Session fixture setup uses session hooks, not tests/conftest.py's hooks.
    request.config.pluginmanager.register(guard)
    request.addfinalizer(lambda: request.config.pluginmanager.unregister(guard))
    with guard.guard_new_threads(scope=lambda: guard.current_scope(request)) as watch_scope:
        yield watch_scope

@pytest.fixture
def w(tmp_path):
    from keeper_util import World
    world = World(tmp_path / "keeper")
    yield world
    world.close()

@pytest.fixture
def tools_importable():
    """Put the repo's ``tools/`` dir on sys.path for one test only.

    tests/test_decisions_render.py used to ``sys.path.insert(0, .../tools)``
    at module import time, leaking the entry into the whole pytest session;
    this fixture scopes the setup and removes the entry again on teardown,
    so importing a tools/ module never mutates the session-wide sys.path.
    """
    tools = str(_TOOLS)
    added = tools not in sys.path
    if added:
        sys.path.insert(0, tools)
    try:
        yield tools
    finally:
        if added and tools in sys.path:
            sys.path.remove(tools)

_NEUTRAL_POLICY = '{"banned_families": [], "off_families": [], "paused_harnesses": {}}'
# Module-level route plans (computed at collection) see the same neutral route
# policy as the per-test fixture below.
_policy_dir = tempfile.mkdtemp(prefix="pg-route-policy-")
atexit.register(shutil.rmtree, _policy_dir, True)
Path(_policy_dir, "route-policy.json").write_text(_NEUTRAL_POLICY)
os.environ["PLANGRAPH_ROUTE_POLICY"] = str(Path(_policy_dir, "route-policy.json"))

def _use_tmpfs_tempdir() -> None:
    # The suite is fsync-bound (SQLite commits); tmpfs avoids slow-disk stalls.
    worker = os.environ.get("PYTEST_XDIST_WORKER")
    if worker:
        # The controller's TMPDIR is inherited. Give non-pytest daemon helpers
        # their own worker root too (tmp_path is already isolated by xdist).
        parent = os.environ.get("TMPDIR")
        path = tempfile.mkdtemp(prefix=f"pgtest-{worker}-", dir=parent)
        atexit.register(shutil.rmtree, path, ignore_errors=True)
        os.environ["TMPDIR"] = path
        tempfile.tempdir = path
        return
    shm = "/dev/shm"
    if not sys.platform.startswith("linux"):
        return
    if os.environ.get("TMPDIR") or os.environ.get("PG_TEST_DISK_TMP"):
        return
    try:
        if not os.access(shm, os.W_OK | os.X_OK):
            return
        st = os.statvfs(shm)
        if st.f_bavail * st.f_frsize < 256 * 1024 * 1024:
            return
        _sweep_dead_pgtest_dirs(shm)
        path = tempfile.mkdtemp(prefix=f"pg{os.getpid()}-", dir=shm)
    except OSError:
        return
    atexit.register(shutil.rmtree, path, ignore_errors=True)
    os.environ["TMPDIR"] = path
    tempfile.tempdir = path

_use_tmpfs_tempdir()

@pytest.fixture(autouse=True)
def hermetic_writer_env(monkeypatch):
    """Keep the writer's identity, config and lane refs out of test setup."""
    for name in (
        "GIT_AUTHOR_NAME",
        "GIT_AUTHOR_EMAIL",
        "GIT_COMMITTER_NAME",
        "GIT_COMMITTER_EMAIL",
        "OPENCODE_DISABLE_PROJECT_CONFIG",
        "OPENCODE_DISABLE_CLAUDE_CODE",
        "OPENCODE_DISABLE_CLAUDE_CODE_SKILLS",
        "FILESIZE_REQUIRE_BASE",
        "NEWCODE_BASE",
        "CHANGELOG_BASE",
        "CLASS_SEARCH_BASE",
    ):
        monkeypatch.delenv(name, raising=False)


@pytest.fixture(autouse=True)
def hermetic_cargo_caches(monkeypatch, tmp_path_factory):
    """Cache cleanup deletes whole directories: never let a test reach the host's real caches."""
    from plangraph.spawner import host_ready
    root = tmp_path_factory.mktemp('cargo-caches')
    # Always replaced: a harness child carries the real shared target in this variable.
    monkeypatch.setenv('PLANGRAPH_CARGO_TARGET_DIR', str(root / 'cargo-target'))
    monkeypatch.setattr(host_ready, '_legacy_cache_roots',
                        lambda: [root / 'pg-target-po', root / 'pg-target-warm'])

@pytest.fixture
def short_socket_dir():
    """Bound Unix sockets avoid pytest's long per-test directory names."""
    with tempfile.TemporaryDirectory(prefix="s-", dir="/tmp") as directory:
        path = Path(directory)
        assert len(os.fsencode(path / "anchor.sock")) < 100
        assert len(os.fsencode(path / "silent.sock")) < 100
        yield path

@pytest.fixture(autouse=True)
def unix_socket_path_guard(monkeypatch, tmp_path_factory):
    """Filesystem Unix sockets must stay short and outside pytest temp roots."""
    bind = socket.socket.bind

    def guarded_bind(sock, address):
        if sock.family == socket.AF_UNIX:
            encoded = os.fsencode(address)
            if encoded and not encoded.startswith(b"\0"):
                path = Path(os.fsdecode(encoded)).absolute()
                assert (len(os.fsencode(path)) < 100 and not path.resolve().is_relative_to(
                    tmp_path_factory.getbasetemp().resolve())), "use short_socket_dir for AF_UNIX binds"
        return bind(sock, address)

    monkeypatch.setattr(socket.socket, "bind", guarded_bind)

from plangraph.spawner import resolver as _resolver
_real_served_models = getattr(_resolver, '_served_models_real', _resolver.served_models)

def _remove_windows_basetemp(root):
    """Retry transient child-process handles as well as read-only git objects."""
    import time
    from _pytest.pathlib import rm_rf
    # Failed assertions in mkstemp hooks can strand CRT descriptors before the
    # caller receives them. At process exit, close only files in our owned root.
    identities = set()
    for path in Path(root).rglob("*"):
        if path.is_file():
            st = path.stat()
            identities.add((st.st_dev, st.st_ino))
    for fd in range(3, 2048):
        try:
            st = os.fstat(fd)
            if (st.st_dev, st.st_ino) in identities:
                os.close(fd)
        except OSError:
            pass
    for attempt in range(31):
        try:
            rm_rf(Path(root))
            return
        except PermissionError:
            if attempt == 30:
                raise  # report the leftover rather than silently leaking it
            time.sleep(1)

def pytest_configure(config):
    config.pluginmanager.register(SharedTempCheck(), 'stray-git-shared-check')
    if sys.platform == "win32" and config.option.basetemp is None:
        # Avoid numbered-root/pytest-current symlink cleanup on Windows mounts
        # affected by the reported WinError 448 (not reproduced on this run).
        # A fresh owned root avoids that machinery without touching old roots.
        root = tempfile.mkdtemp(prefix="pg-win-pytest-")
        config.option.basetemp = str(Path(root) / "tests")
        atexit.register(_remove_windows_basetemp, root)
    config.addinivalue_line('markers', 'real_probe: exercise the real served-model probe, not the host stub')
    config.addinivalue_line('markers', 'writer_change_check: keep the D-3236 writer no-change check live')
    config.addinivalue_line('markers', 'real_build_probe: run the real `pg-spawnd host build-target` probe, not the fixed placement')
    config.addinivalue_line('markers', 'real_base_fresh: use real admission against a local origin')
    config.addinivalue_line('markers', 'pinned_base: stub admission even inside a real_base_fresh module')
    config.addinivalue_line('markers', 'timeout(seconds, reason=None): per-phase budget; exemptions require a reason')

@pytest.fixture
def real_served_models():
    return _real_served_models

@pytest.fixture
def fixed_catalog_rows(monkeypatch):
    """Exact-order probes use declared leg tiers, never ambient catalog rows."""
    from plangraph.planner.routing import plan_spawn
    monkeypatch.setitem(plan_spawn.__kwdefaults__, 'catalog_rows', ())

@pytest.fixture(autouse=True)
def hermetic_spawner_host(monkeypatch, tmp_path_factory, request):
    """UNKNOWN host; tests opt into providers with PLANGRAPH_PROVIDERS_FILE."""
    root = tmp_path_factory.mktemp('empty-autoos')
    monkeypatch.setenv('AUTOOS_ROOT', str(root))
    providers = tmp_path_factory.mktemp('empty-providers') / 'providers.json'
    monkeypatch.setenv('PLANGRAPH_PROVIDERS_FILE', str(providers))
    state = tmp_path_factory.mktemp('xdg-state')  # never the production spawner/leg state (D-2844)
    # An absent child of the already-owned state root costs no extra mkdir.
    # Keep HOME for git/SSH/toolchains; a nonempty XDG root prevents gateway
    # lookup from falling back to the operator's HOME/.config.
    monkeypatch.setenv('XDG_CONFIG_HOME', str(state / 'config'))
    monkeypatch.setenv('XDG_STATE_HOME', str(state))
    monkeypatch.setenv('PLANGRAPH_SPAWN_STATE', str(state / 'plangraph'))
    monkeypatch.setenv('ROUTING_STATE_DIR', str(state / 'routing'))  # the host session counter, never the operator's
    # Run completions go to the spawning session's fleet inbox: never a live session's.
    monkeypatch.setenv('FLEET_STATE_DIR', str(state / 'fleet'))
    monkeypatch.delenv('FLEET_SESSION_NAME', raising=False)
    monkeypatch.delenv('PLANGRAPH_SPAWN_PARENT_SESSION', raising=False)
    # A placed spawner run exports its host identity; a test's registry names other hosts.
    for name in ('PLANGRAPH_HOST', 'PLANGRAPH_HOST_NAME', 'PLANGRAPH_PLACED_HOST', 'PLANGRAPH_PLACEMENT_REASON'):
        monkeypatch.delenv(name, raising=False)
    monkeypatch.setenv('PLANGRAPH_CATALOG_DB', str(state / 'absent-catalog.db'))
    from plangraph.routing_support import catalog_db
    monkeypatch.setattr(catalog_db, 'DEFAULT_DB_PATH', state / 'absent-catalog.db')
    monkeypatch.setenv('PLANGRAPH_LEG_PROBE_TTL_S', '0')
    # Services remain default-on, but never construct the production adapter.
    from plangraph.routing_support import leg_state_flag
    from types import SimpleNamespace
    reader = SimpleNamespace(enabled=True, leg_status=lambda *a, **k: dict(state='ok', evidence=None))
    monkeypatch.setattr(leg_state_flag, 'default_reader', lambda: reader)
    # Route mechanics tests run under a neutral route policy; the operator's
    # live lists (planner/route_policy.json) are pinned in test_registry_route.py.
    neutral = state / 'route-policy.json'
    neutral.write_text(_NEUTRAL_POLICY)
    monkeypatch.setenv('PLANGRAPH_ROUTE_POLICY', str(neutral))
    # Credential scrubbing below also removes GIT_CONFIG_KEY_*; do not leave
    # an inherited count pointing at missing key/value pairs in subprocesses.
    for name in list(os.environ):
        if name == 'GIT_CONFIG_COUNT' or name.startswith(('GIT_CONFIG_KEY_', 'GIT_CONFIG_VALUE_')):
            monkeypatch.delenv(name)
    for name in list(os.environ):
        if re.search(r'(KEY|TOKEN|SECRET|PASSWORD|CREDENTIAL|AUTH|BEARER)', name, re.I) or name.upper().startswith(('AUTOOS_', 'OMNIROUTE', 'OPENROUTER', 'MIMO', 'DEEPSEEK',
                                    'ANTHROPIC', 'OPENAI', 'GEMINI', 'QODER')) and name != 'AUTOOS_ROOT':
            monkeypatch.delenv(name)
    # An inherited OPENCODE_CONFIG_CONTENT is a gateway endpoint source (its
    # providers.mimo/omniroute settings.baseURL defeats the I6 fail-closed
    # path); tests opt into config with monkeypatch.setenv, never inherit it.
    monkeypatch.delenv('OPENCODE_CONFIG_CONTENT', raising=False)
    # Admission renders gateway providers like launch (I6): a dead-port URL keeps
    # gateway legs admissible; no-URL tests delenv it themselves.
    monkeypatch.setenv('PLANGRAPH_GATEWAY_URL', 'http://127.0.0.1:9/v1')
    # Fake writers exit 0 without touching the checkout they run in; the D-3236
    # no-change check is exercised only by tests marked writer_change_check.
    if 'writer_change_check' not in request.keywords:
        from plangraph.spawner import opencode_isolation
        monkeypatch.setattr(opencode_isolation, 'record_baseline', lambda job, work_dir, live_jobs=(): None)
    from plangraph.spawner import resolver
    probe = resolver.served_models
    probe.cache_clear()
    def unknown(config, **kwargs):
        return None
    unknown.cache_clear = probe.cache_clear
    if request.node.get_closest_marker('real_probe') is None:
        monkeypatch.setattr(resolver, 'served_models', unknown)
        # Async spawn retains the real-function alias; stub both entry points.
        monkeypatch.setattr(resolver, '_served_models_real', unknown)
        def forbidden_probe(*args, **kwargs):
            pytest.fail('Host binary probe requires @pytest.mark.real_probe', pytrace=False)
        monkeypatch.setattr(resolver, '_probe_served_models', forbidden_probe)
    original_which = shutil.which
    monkeypatch.setattr(shutil, 'which', lambda command, *a, **kw:
                        (original_which(command, *a, **kw) or command)
                        if command in ('agy', 'qodercli') else original_which(command, *a, **kw))
    yield
    probe.cache_clear()

@pytest.fixture(autouse=True)
def fake_base_fresh(monkeypatch, request):
    if (request.node.get_closest_marker('real_base_fresh') is None
            or request.node.get_closest_marker('pinned_base') is not None):
        from plangraph.spawner import base_fresh
        fresh = lambda *a, **k: dict(ok=True, reason=None, origin_sha='0' * 40, base_sha='0' * 40, behind=0)
        monkeypatch.setattr(base_fresh, 'base_fresh', fresh)
        monkeypatch.setattr(base_fresh, '_check', fresh)

_PG = os.environ.get("PG_KEEPER_BACKEND") == "postgres"
#: tests that read the SQLite file itself (contract: dump/copy ``keeper.db`` via stdlib sqlite3).
_READS_SQLITE_FILE = {
    "tests/test_keeper_brief.py::test_brief_stats_reports_median_and_p90",   # opens the file mode=ro
    "tests/test_keeper_cli.py::test_cli_admin_init_add_principal_verify",    # inspects the db file
    "tests/contract/test_events.py::test_chain_verifies_from_outside",
    "tests/contract/test_events.py::test_event_payload_and_actor_attribution",
    "tests/contract/test_events.py::test_admin_verify_passes_and_flags_tampering",
}

def _targets_browser_dir(config) -> bool:
    """True when the invocation explicitly points at tests/browser (path or -m)."""
    args = list(getattr(config.option, "file_or_dir", None) or [])
    if any("browser" in str(a) for a in args):
        return True
    return "browser" in (getattr(config.option, "markexpr", "") or "")

def pytest_ignore_collect(collection_path, config):
    # UI-BROWSER-TESTS W1: tests/browser needs Playwright and runs in its own CI
    # job, so the default ``pytest tests`` never collects it (explicit paths win).
    if collection_path.name == "browser" and collection_path.parent.name == "tests":
        if not _targets_browser_dir(config):
            return True
    if _PG and collection_path.suffix == ".py" and collection_path.name.startswith("test_"):
        if "contract" not in collection_path.parts:
            try:
                text = collection_path.read_text(encoding="utf-8")
            except OSError:
                return None
            if "sqlite3" in text and "test_keeper_pg_" not in collection_path.name:
                return True
    return None
from _split_ci_environment import shard_items, shard_selector
_COMMITTED_QUARANTINE = Path(__file__).resolve().parent / 'quarantine.json'
def pytest_collection_modifyitems(config, items):
    if os.environ.get('PYTEST_SHARD'):
        if os.environ.get('PYTEST_SHARD_WORKERS'):
            workers = None
        elif (isinstance(getattr(config, 'workerinput', None), dict)
              and type(config.workerinput.get('workercount')) is int
              and config.workerinput['workercount'] > 0):
            workers = config.workerinput['workercount']
        else:
            numproc = getattr(getattr(config, 'option', None), 'numprocesses', None)
            if type(numproc) is int and numproc > 0:
                workers = numproc
            elif numproc in ('auto', 'logical'):
                workers = _oom_worker_count(os.cpu_count() or 1)
            else:
                workers = None
        selected = shard_items(items, os.environ['PYTEST_SHARD'], workers=workers)
        identities = {id(item) for item in selected}
        config.hook.pytest_deselected(items=[item for item in items if id(item) not in identities])
        items[:] = selected
    if sys.platform == "win32":
        from win_skips import skip_reason
        for item in items:
            reason = skip_reason(item.nodeid, sys.platform, item.fixturenames)
            if reason:
                item.add_marker(pytest.mark.skip(reason=reason))
    if _PG:
        kept, dropped = [], []
        for item in items:
            (dropped if item.nodeid.split("@", 1)[0] in _READS_SQLITE_FILE else kept).append(item)
        if dropped:
            config.hook.pytest_deselected(items=dropped)
            items[:] = kept
    # Without PYTEST_QUARANTINE_FILE the committed ledger applies in xfail mode as of now.
    ledger = os.environ.get('PYTEST_QUARANTINE_FILE')
    if ledger or _COMMITTED_QUARANTINE.is_file():
        from datetime import datetime, timezone
        from _split_ci_environment import quarantine_items

        try:
            now = datetime.fromisoformat(os.environ['PYTEST_QUARANTINE_AS_OF'] if ledger else
                                         os.environ.get('PYTEST_QUARANTINE_AS_OF') or datetime.now(timezone.utc).isoformat())
        except (KeyError, ValueError) as exc:
            raise pytest.UsageError('PYTEST_QUARANTINE_AS_OF must be the shared UTC run timestamp') from exc
        mode = os.environ.get('PYTEST_QUARANTINE_MODE', 'blocking' if ledger else 'xfail')
        ledger = ledger or _COMMITTED_QUARANTINE
        selected, active = quarantine_items(items, Path(ledger), mode, now)
        identities = {id(item) for item in selected}
        config.hook.pytest_deselected(items=[item for item in items if id(item) not in identities])
        items[:] = selected
        import warnings
        for nodeid, owner in sorted(active.items()):
            warnings.warn(pytest.PytestWarning(f'QUARANTINED {nodeid} owner={owner} mode={mode}'))

@pytest.fixture
def fake_ownership(monkeypatch):
    """r3 V3: stub pids are "ours" (fixed token) and invisible in /proc, so no test depends on which
    host pids are live; our real descendants keep their real identity.  Opt-in per file."""
    import os
    from plangraph.spawner import proc_kill
    from plangraph.spawner.runner import SpawnerRunner
    real_stat, real_identity = proc_kill._stat, proc_kill.root_identity
    born = real_stat(os.getpid())[4]   # only processes started after this test session exist for the stubbed view
    monkeypatch.setattr(proc_kill, '_stat', lambda pid, root='/proc': (lambda st: st if st and st[4] >= born else None)(real_stat(pid, root)))
    monkeypatch.setattr(SpawnerRunner, 'identity_provider', staticmethod(lambda pid, **k: real_identity(pid, **k) or 'fake-token'))
def pytest_sessionfinish(session, exitstatus):
    # A shard or an explicit quarantine-only run can legitimately be empty.
    quarantine_only = (os.environ.get('PYTEST_QUARANTINE_FILE') and
                       os.environ.get('PYTEST_QUARANTINE_MODE') == 'quarantine')
    if exitstatus == pytest.ExitCode.NO_TESTS_COLLECTED and (os.environ.get('PYTEST_SHARD') or quarantine_only):
        session.exitstatus = pytest.ExitCode.OK
@pytest.fixture(autouse=True)
def isolated_build_cache(tmp_path, monkeypatch):
    """Isolate disk and default RAM readings; admission tests override either seam."""
    monkeypatch.setenv('PLANGRAPH_CARGO_TARGET_DIR', str(tmp_path.with_name(tmp_path.name + '-cargo-target')))
    monkeypatch.setenv('PLANGRAPH_DISK_FLOOR_GB', '0')
    monkeypatch.setenv('PLANGRAPH_CARGO_CLEANUP_WAIT_S', '0')  # cleanup tests that wait for a lease set it
    monkeypatch.setenv('PLANGRAPH_ADMISSION_WAIT_S', '0')  # no real waiting for room in tests; wait tests set it
    from plangraph.spawner import seat_spawn, overflow
    default_memory, default_read = overflow.available_memory_mb, Path.read_text
    def guarded_memory():
        """The real admission reader only runs where a test fed it a fake /proc/meminfo."""
        if overflow.os.name == 'nt':
            return default_memory()
        import io
        real_open, opened = io.open, []
        def spy(file, *args, **kwargs):
            opened.append(str(file))
            return real_open(file, *args, **kwargs)
        io.open = spy
        try:
            memory = default_memory()
        finally:
            io.open = real_open
        if '/proc/meminfo' in opened:
            raise AssertionError('spawner test reached the real host memory reader; pin it with the admission_memory fixture')
        return memory
    monkeypatch.setattr(overflow, 'available_memory_mb', guarded_memory)
    def resources(service):
        return 0, (64000 if overflow.available_memory_mb is guarded_memory and Path.read_text is default_read else overflow.available_memory_mb())
    monkeypatch.setattr(seat_spawn, 'resources', resources)

@pytest.fixture(autouse=True)
def own_harness_off(monkeypatch):
    """Route tests see each leg's registered harness, not the host's installed clients; tests of
    own-harness routing set ``SpawnService.client_probe`` or unset this variable."""
    monkeypatch.setenv('PLANGRAPH_OWN_HARNESS', 'off')

@pytest.fixture
def admission_memory(monkeypatch):
    """Pin the MemAvailable reading that spawner admission sees; the fixture value decides, never the host."""
    from plangraph.spawner import overflow, seat_spawn
    def pin(megabytes=64000):
        monkeypatch.setattr(overflow, 'available_memory_mb', lambda: megabytes)
        monkeypatch.setattr(seat_spawn, 'resources', lambda service: (0, megabytes))
        return megabytes
    return pin

@pytest.fixture(autouse=True)
def fixed_build_placement(request, monkeypatch, tmp_path_factory):
    """Answer `pg-spawnd host build-target` with a fixed placement on no mount.

    Preflight and spawner launches ask the installed Rust projection where to build; a test that
    does not exercise that probe must not depend on which pg-spawnd a host has installed, nor trip
    over its own subprocess patches. host_ready_source gets its own copy of the subprocess module
    whose run answers that one command, so tests that patch the shared subprocess.run see only
    their own calls.

    Autouse, so no test answers it from the host's installed binary; a test that exercises the real
    probe carries the `real_build_probe` marker. Every answered command is appended to the list this
    fixture returns (`build_probe_argv`); an unmarked call the fixed placement cannot answer
    (`--inventory`) fails before the binary runs."""
    if request.node.get_closest_marker('real_build_probe') is not None:
        return None
    import json, types
    from plangraph.spawner import host_ready_source as source
    default_target = str(tmp_path_factory.mktemp('probe') / 'cargo-target')
    real_run = subprocess.run
    recorded = []
    def run(argv, *args, **kwargs):
        if list(argv[1:3]) == ['host', 'build-target'] and '--inventory' in argv:
            pytest.fail('Build target binary requires @pytest.mark.real_build_probe: '
                        f'the fixed placement does not answer {" ".join(map(str, argv[1:]))}', pytrace=False)
        if list(argv[1:3]) == ['host', 'build-target']:
            recorded.append(tuple(argv))
            # Like the probe, an explicit PLANGRAPH_CARGO_TARGET_DIR names the primary target.
            primary = (kwargs.get('env') or os.environ).get('PLANGRAPH_CARGO_TARGET_DIR') or default_target
            reply = json.dumps({'schema': 1, 'primary': primary, 'skipped': [], 'mount': None, 'device': 1,
                                'inode': 1, 'samples': [], 'free_bytes': 1 << 40, 'total_bytes': 1 << 40})
            return subprocess.CompletedProcess(argv, 0, reply, '')
        return real_run(argv, *args, **kwargs)
    probe = types.ModuleType('subprocess')
    probe.__dict__.update(vars(subprocess), run=run)
    monkeypatch.setattr(source, 'subprocess', probe)
    real_binary = source.build_target_binary
    def binary():
        # A host without an installed pg-spawnd still gets the fixed placement; the name is only argv[0].
        try:
            return real_binary()
        except (OSError, RuntimeError):
            return 'pg-spawnd'
    monkeypatch.setattr(source, 'build_target_binary', binary)
    return recorded


@pytest.fixture
def build_probe_argv(fixed_build_placement):
    """The build-target commands the fixed placement answered in this test, oldest first."""
    if fixed_build_placement is None:
        pytest.fail('build_probe_argv records the fixed placement; a real_build_probe test has none')
    return fixed_build_placement
