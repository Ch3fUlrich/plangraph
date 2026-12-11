#!/usr/bin/env python3
"""Run tests in a bounded Linux slice or a Windows kill-on-close job."""
import asyncio
from contextlib import contextmanager, nullcontext
import importlib.util
from itertools import count
import json
import os
import re
from pathlib import Path
import shlex
import shutil
import signal
import subprocess
import sys
import tempfile
import tomllib
from urllib.parse import urlencode


def nextest_policy_error(text):
    """Return the deadline policy violation, if any, in the nextest configuration."""
    marker = "_plangraph_timeout_reason"
    while marker in text:
        marker += "_"
    annotated = re.sub(
        r"(?m)^([ \t]*#[ \t]*reason:[ \t]*\S[^\n]*\n(?:[ \t]*#[^\n]*\n)*"
        r"[ \t]*\[[^\n]+\][^\n]*$)", rf"\1\n{marker} = true", text)
    profiles = tomllib.loads(annotated).get("profile", {})
    limit = profiles.get("default", {}).get("slow-timeout")
    if (not isinstance(limit, dict) or type(limit.get("terminate-after")) is not int
            or limit["terminate-after"] <= 0 or limit.get("on-timeout", "fail") != "fail"):
        return "nextest profile.default must fail tests at a finite deadline"
    overrides = [override for profile in profiles.values() for override in profile.get("overrides", [])]
    overrides.extend(profile for name, profile in profiles.items() if name != "default")
    if any({"slow-timeout", "leak-timeout"} & override.keys() and marker not in override for override in overrides):
        return "nextest timeout override requires a nonempty # reason:"


def _job_api():
    try:
        from plangraph.spawner.winjob import WinJobApi
    except ImportError:
        path = Path(__file__).resolve().parents[1] / "src/plangraph/spawner/winjob.py"
        spec = importlib.util.spec_from_file_location("pgtest_winjob", path)
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        WinJobApi = module.WinJobApi
    return WinJobApi()


def main(argv=None, *, platform=None, job_api=None):
    command = list(sys.argv[1:] if argv is None else argv)
    if not command:
        print("usage: pgtest <command> [args ...]", file=sys.stderr)
        return 2
    platform = sys.platform if platform is None else platform
    if platform == "win32":
        api = job_api if job_api is not None else _job_api()
        job = api.create_job()
        child = None
        try:
            child = subprocess.Popen(command)
            api.assign(job, child.pid)
            return child.wait()
        finally:
            api.close(job)
            if child is not None and child.poll() is None:
                child.kill()
                child.wait()
    args = ["nice", "-n", "10"]
    if platform.startswith("linux") and shutil.which("systemd-run"):
        args += ["systemd-run", "--user", "--scope", "-q", "--collect",
                 "--slice=agent-tests.slice", "-p",
                 "MemoryMax=" + os.environ.get("PGTEST_MEMORY_MAX", "2G"), "--"]
    else:
        print("pgtest: warning: systemd-run unavailable; running under nice only", file=sys.stderr)
    os.execvp(args[0], args + command)


def run_test_process(command, *, taskkill_timeout, **kwargs):
    """Kill the command's tree on timeout/interruption, including nested Linux sessions."""
    timeout = kwargs.pop('timeout')
    input_text = kwargs.pop('input', None)
    if input_text is not None:
        kwargs['stdin'] = subprocess.PIPE
    tree = None
    if sys.platform.startswith('linux'):
        # Reuse checkout-local helpers without requiring an installed package.
        spec = importlib.util.spec_from_file_location(
            'preflight_proc_kill', Path(__file__).resolve().parents[1]
            / 'src/plangraph/spawner/proc_kill.py')
        tree = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(tree)
    with subprocess.Popen(command, **kwargs, start_new_session=os.name == 'posix') as process:
        ident = tree.root_identity(process.pid) if tree else None
        try:
            if input_text is None:
                stdout, stderr = process.communicate(timeout=timeout)
            else:
                stdout, stderr = process.communicate(input=input_text, timeout=timeout)
        except BaseException:
            if tree:
                members = {}
                try:
                    os.killpg(process.pid, signal.SIGSTOP)
                    # Freeze discovered sessions before rescanning: their children
                    # must remain attached until every potential parent is stopped.
                    while True:
                        added = tree.snapshot(process.pid, ident).items() - members.items()
                        if not added:
                            break
                        for pid, start in added:
                            if tree.alive(pid, start):
                                try:
                                    os.kill(pid, signal.SIGSTOP)
                                except ProcessLookupError:
                                    pass
                        members.update(added)
                    asyncio.run(tree.finish(process.pid, ident, members))
                finally:
                    try:
                        os.killpg(process.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
            elif os.name == 'posix':
                try:
                    os.killpg(process.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
            else:
                subprocess.run(['taskkill', '/F', '/T', '/PID', str(process.pid)],
                               capture_output=True, timeout=taskkill_timeout)
                process.kill()
            process.communicate()
            raise
        return subprocess.CompletedProcess(command, process.returncode, stdout, stderr)


def selected_count(partial):
    """Selected test count from the selector's first output line (JSON plan), else "unknown"."""
    if isinstance(partial, bytes):
        partial = partial.decode("utf-8", "replace")
    try:
        return len(json.loads((partial or "").splitlines()[0])["tests"])
    except (ValueError, KeyError, IndexError, TypeError):
        return "unknown"


def cargo_path(env):
    """env's PATH with the rustup bin directory first: the first existing one of $CARGO_HOME/bin
    and ~/.cargo/bin. Non-login shells and services leave it off PATH, and only the rustup proxy
    honours rust-toolchain.toml. Unchanged when that directory is on PATH already or absent.
    Mirrors pg_worker_core::cargo_bin::path_with_cargo for the Python tools."""
    path = env.get("PATH", "")
    home = env.get("HOME") or str(Path.home())
    candidates = [Path(env["CARGO_HOME"]) / "bin"] if env.get("CARGO_HOME") else []
    for directory in (*candidates, Path(home) / ".cargo/bin"):
        if directory.is_dir():
            if str(directory) in path.split(os.pathsep):
                return path
            return os.pathsep.join(part for part in (str(directory), path) if part)
    return path


def test_environment(root, env, *, timeout=30):
    """A pre-push caller's Git context must not select a fixture's repository."""
    local = set(subprocess.check_output(
        ["git", "rev-parse", "--local-env-vars"], cwd=root, env=env,
        text=True, stderr=subprocess.DEVNULL, timeout=timeout).upper().splitlines())
    local.update({"GIT_PREFIX", "GIT_NAMESPACE", "GIT_CEILING_DIRECTORIES",
                  "GIT_DISCOVERY_ACROSS_FILESYSTEM"})
    return {key: value for key, value in env.items()
            if key.upper() not in local
            and not key.upper().startswith("GIT_CONFIG")}


@contextmanager
def affected_pytest():
    """Allocate a scratch root and a distinct basetemp for each pytest process."""
    temporary = tempfile.TemporaryDirectory(prefix="pg-affected-")
    with temporary as scratch:
        with open(Path(scratch) / ".lease", "xb") as lease:
            inherited = {}
            if os.name == "posix":
                import fcntl
                fcntl.flock(lease, fcntl.LOCK_EX)
                # A surviving pytest controller still protects its scratch if the selector dies.
                inherited["pass_fds"] = (lease.fileno(),)
            lease.write(b"plangraph-affected-pytest-v1\n")
            lease.flush()
            attempts = count()

            def run(command, **kwargs):
                basetemp = str(Path(scratch) / f"pytest-{next(attempts)}")
                return subprocess.run([*command[:3], "--basetemp", basetemp, *command[3:]],
                                      **inherited, **kwargs)

            try:
                yield scratch, run
            finally:
                # Keep the lease held until the scratch files have been removed.
                if inherited:
                    temporary.cleanup()


POSTGRES_TEST_NAMES = frozenset({
    "test_keeper_pg_unit.py", "test_keeper_pg_parity.py", "test_keeper_pg_copy.py",
    "test_projector_ddl.py", "test_worker_claim.py", "test_claim_parity_dispatch.py",
})
_KEEPER_TEST_IMPORT = re.compile(r"keeper_util|door_util|plangraph\.keeper|from plangraph import")
KEEPER_TEST_RE = re.compile(r"^tests/test_keeper_[^/]+\.py$")
POSTGRES_BIN_GLOBS = ("/usr/lib/postgresql/*/bin", "/usr/local/pgsql/bin", "/opt/homebrew/opt/postgresql@16/bin")
POSTGRES_TEST_DSN = "PLANGRAPH_TEST_PG_DSN"
KEEPER_POSTGRES_ENV = (POSTGRES_TEST_DSN, "PG_DSN", "PG_KEEPER_BACKEND")


def postgres_test_source(path, source=""):
    """Classify the same contract and keeper paths in local and CI entry sets."""
    path = Path(path)
    if path.parts[:2] == ("tests", "contract"):
        return True
    return path.parent == Path("tests") and (
        path.name in POSTGRES_TEST_NAMES or KEEPER_TEST_RE.fullmatch(path.as_posix()) is not None
        or _KEEPER_TEST_IMPORT.search(source) is not None)


def keeper_postgres_files(root, changed):
    """Select existing keeper test files from the affected set."""
    files = set()
    for path in dict.fromkeys(Path(c).as_posix() for c in changed):
        file = Path(root) / path
        if path.startswith("tests/") and file.suffix == ".py" and file.is_file() \
                and (postgres_test_source(path) or postgres_test_source(path, file.read_text(encoding="utf-8"))):
            files.add(path)
    return sorted(files)


def postgres_bin(env, search=POSTGRES_BIN_GLOBS):
    """The directory with initdb and pg_ctl: PG_BIN, then PATH, then the usual install places."""
    names = ("initdb", "pg_ctl", "createdb")
    candidates = [Path(env["PG_BIN"])] if env.get("PG_BIN") else []
    candidates += [Path(d) for d in env.get("PATH", "").split(os.pathsep) if d]
    for pattern in search:
        candidates += sorted(Path("/").glob(pattern.lstrip("/")), reverse=True)
    for directory in candidates:
        if all(shutil.which(name, path=str(directory)) for name in names):
            return directory
    return None


@contextmanager
def disposable_postgres(directory, env):
    """Use an owner-only Unix socket directory for the trust-authenticated fixture."""
    def tool(name, *args):
        binary = shutil.which(name, path=str(directory))
        subprocess.run([binary, *args], env=env, check=True, capture_output=True, timeout=60)

    with tempfile.TemporaryDirectory(prefix="pgkeeper-") as scratch:
        data = Path(scratch) / "data"
        tool("initdb", "-D", str(data), "-U", "postgres", "--auth=trust")
        # PostgreSQL parses -k as a directory list. pg_ctl passes -o via a shell.
        socket_setting = '"' + scratch.replace('"', '""') + '"'
        running = False
        try:
            tool("pg_ctl", "-D", str(data), "-w", "-o",
                 f"-c listen_addresses='' -k {shlex.quote(socket_setting)}", "-l",
                 str(Path(scratch) / "log"), "start")
            running = True
            tool("createdb", "-h", scratch, "-U", "postgres", "keeper")
            yield "postgresql://postgres@/keeper?" + urlencode({"host": scratch})
        finally:
            if running or (data / "postmaster.pid").is_file():
                tool("pg_ctl", "-D", str(data), "-m", "immediate", "-w", "stop")


POSTGRES_REFERENCE_REQUEST = """
import os
import psycopg
from psycopg.conninfo import conninfo_to_dict

dsn = os.environ['PG_DSN']
target = conninfo_to_dict(dsn)
hosts = (target.get('host') or '').split(',')
if not all(hosts) or not target.get('dbname') or target.get('service') or target.get('hostaddr'):
    raise SystemExit(2)
with psycopg.connect(dsn, connect_timeout=5) as connection:
    if connection.execute('SELECT 1').fetchone() != (1,):
        raise SystemExit(1)
"""


def keeper_postgres_head(root, env):
    """A dirty or unverifiable checkout can only report a workspace result."""
    def git(*args):
        return subprocess.check_output(["git", *args], cwd=root, stderr=subprocess.DEVNULL,
                                       env=dict(env, GIT_OPTIONAL_LOCKS="0"), text=True, timeout=10).strip()

    try:
        return "workspace" if git("status", "--porcelain", "--untracked-files=all") else git("rev-parse", "HEAD")
    except (OSError, subprocess.SubprocessError):
        return "workspace"


def run_keeper_postgres(root, changed, env, *, runner=subprocess.run, search=POSTGRES_BIN_GLOBS):
    """Run changed keeper files on a disposable or explicitly authorized test database."""
    files = keeper_postgres_files(root, changed)
    if not files:
        return 0
    head = keeper_postgres_head(root, env)
    authorized = env.get(POSTGRES_TEST_DSN)
    directory = postgres_bin(env, search) if not authorized and os.name == "posix" else None
    # Discard libpq defaults, including PGHOSTADDR, which can override a socket host.
    pg_env = {key: value for key, value in env.items() if key not in KEEPER_POSTGRES_ENV
              and (not key.startswith("PG") or key.startswith("PG_"))}

    def probe(script):
        return subprocess.run([sys.executable, "-c", script], cwd=root, env=pg_env,
                              capture_output=True, timeout=15).returncode

    def run():
        if not authorized and directory is None:
            reason = ("no Postgres binaries on this host" if os.name == "posix"
                      else "private Unix socket fixture unavailable on this platform")
            print(f"keeper-postgres: SKIPPED: {reason} (set PG_BIN or {POSTGRES_TEST_DSN})", flush=True)
            return None
        if probe("import psycopg; from psycopg.conninfo import conninfo_to_dict"):
            status = "FAIL" if authorized else "SKIPPED"
            print(f"keeper-postgres: {status}: Python cannot import psycopg with {sys.executable}", flush=True)
            return 1 if authorized else None
        fixture = nullcontext(authorized) if authorized else disposable_postgres(directory, pg_env)
        with fixture as dsn:
            pg_env.update(PG_DSN=dsn, PG_KEEPER_BACKEND="postgres")
            preflight = probe(POSTGRES_REFERENCE_REQUEST)
            if preflight:
                reason = ("test DSN requires explicit host and database without service or hostaddr" if preflight == 2
                          else "reference request failed")
                print(f"keeper-postgres: FAIL: {reason}", flush=True)
                return 1
            command = [sys.executable, "-m", "pytest", *files]
            return runner(command, cwd=root, env=pg_env).returncode

    try:
        code = run()
    except (OSError, subprocess.SubprocessError) as exc:
        print(f"keeper-postgres: FAIL: fixture setup, preflight, or teardown failed ({type(exc).__name__})", flush=True)
        code = 1
    if head != keeper_postgres_head(root, env):
        head = "workspace"
    result = "skipped" if code is None else "failed" if code else "passed"
    print(f"KEEPER_POSTGRES head={head} result={result}", flush=True)
    return code


def affected_postgres_runner(pytest):
    """Use the affected-test recorder to recognize PostgreSQL batches with no executed tests."""
    def recorded(command, *, cwd, env):
        code, outcomes, _ = pytest(command[3:], test_env=env)
        if not code and not outcomes:
            print("keeper-postgres: FAIL: no test outcomes recorded", flush=True)
            code = 1
        elif code == 5 or (not code and set(outcomes.values()) == {"skipped"}):
            print("keeper-postgres: SKIPPED: no selected PostgreSQL tests executed", flush=True)
            code = None
        return subprocess.CompletedProcess(command, code)

    return recorded


if __name__ == "__main__":
    sys.exit(main())


def affected_summary(batches):
    """(exit code, final line) of a run: the first failing batch's code, one line a machine can read."""
    batches = [(label, code) for label, code in batches if code is not None]
    failed = [code for _, code in batches if code]
    code = failed[0] if failed else 0
    return code, f"AFFECTED rc={code} batches={len(batches)} failed={len(failed)}"


_REPORTED = []


def report_batches(batches):
    """Print the result line last (readers never infer it from the tail of pytest output); return the exit code."""
    code, line = affected_summary(batches)
    _REPORTED.append(True)
    print(line, flush=True)
    return code


def run_flag_in(options):
    """Whether argv tokens spell `--run` (or its accepted abbreviation `--ru`); nothing after `--` is a flag."""
    if "--" in options:
        options = options[: options.index("--")]
    return any(len(arg) >= 4 and "--run".startswith(arg) for arg in options)


def with_result_line(run, wants_run):
    """Run `run()`; a `--run` that ends without any batch reported (a refusal, an argparse exit, a
    collection-only run, an operational error) still prints the one AFFECTED line, nonzero on any
    failure. `wants_run()` is the one run-mode decision, taken from the parser itself."""
    _REPORTED.clear()

    def finish(code):
        if not _REPORTED and wants_run():
            print(f"AFFECTED rc={code} batches=0 failed={1 if code else 0}", flush=True)

    try:
        code = run()
    except SystemExit as exit_:
        finish(exit_.code if isinstance(exit_.code, int) else int(exit_.code is not None))
        raise
    except Exception:
        finish(1)
        raise
    finish(code)
    return code


def build_fleet_spawnd(root, env):
    """Build pg-spawnd from the selected checkout (a push preflight runs in a detached one); a failing exit code, else None."""
    print('fleet tests: building pg-spawnd from the selected checkout', flush=True)
    try:
        build = subprocess.run(
            ['cargo', 'build', '--locked', '--manifest-path', 'rust/Cargo.toml', '-p', 'pg-spawnd'],
            cwd=root, env=env)
    except OSError as error:
        print(f'CARGO FAIL: could not prepare pg-spawnd ({error})', file=sys.stderr)
        return 1
    return build.returncode or None


def affected_parser(description):
    """The argument parser of tools/affected_tests.py (here so the run-mode decision and `_main` share it)."""
    import argparse

    parser = argparse.ArgumentParser(description=description)
    parser.add_argument("--base", default="")
    parser.add_argument("--head", help="committed comparison endpoint; exclude local changes")
    parser.add_argument("--run", action="store_true")
    parser.add_argument("--full", action="store_true", help="run the whole suite (or the --within paths, unfiltered by selection) through the same runner as an affected run")
    parser.add_argument("--require-tests", action="store_true", help="refuse a successful run with no executed tests")
    parser.add_argument("--fleet-spawnd-prebuilt", action="store_true", help=argparse.SUPPRESS)
    parser.add_argument("--collect-only", action="store_true", help="validate the unsharded selection without running tests")
    parser.add_argument("--local", action="store_true", help="follow shared-asset consumers; refuse full-suite execution")
    parser.add_argument("--files-only", action="store_true", help="local hook: explicit affected files and bounded suite-control checks; never collect the whole tree")
    parser.add_argument("--loud", action="store_true", help="pytest's default report, no quiet flags")
    parser.add_argument("--skip-postgres", action="store_true", help="defer the Postgres suite to train CI")
    parser.add_argument("--keep-local-bound", action="store_true", help="keep the local test bound for spawner/planner core changes (the pre-push hook has a fixed deadline)")
    parser.add_argument("--parts-union", action="store_true", help="a pushed batch or train selects the union of every part's changed files, not only the files parts share")
    parser.add_argument("--maxfail", type=int, default=0)
    parser.add_argument("--changed", action="append", help="explicit sample path (repeatable); bypass git diff")
    parser.add_argument("-n", "--workers", default="auto")
    parser.add_argument("--within", nargs="+", action="extend", help="restrict selection to given paths")
    parser.add_argument("--root", default=None, help="repository root")
    return parser


def flake_labels(failed, first_rerun, second_rerun, hashes, parallel=True):
    """FLAKY needs an explicit pass on both reruns and one tree hash around every run.

    FAILED-IN-PARALLEL needs workers that actually ran (parallel); a serial sequence has none."""
    stable = None not in hashes and len(set(hashes)) == 1
    lines = []
    for nodeid in failed:
        low, high = first_rerun.get(nodeid), second_rerun.get(nodeid)
        if "passed" in (low, high) and not stable:
            lines.append(f"FAILED-THEN-PASSED: {nodeid}")
        elif parallel and low == "passed" and high == "failed":
            lines.append(f"FAILED-IN-PARALLEL: {nodeid}")
        elif low == high == "passed":
            lines.append(f"FLAKY (rerun -n0; a parallel race is not excluded): {nodeid}")
    return lines


def recorded_timeouts(directory):
    """(timed-out node ids, faulthandler dumps) from the timeout plugin's record directory
    (tests/_split_ci_environment.py TIMEOUT_DIR_ENV): every listed SIGALRM timeout, plus the
    test a non-empty backstop dump of the same process names (that hang killed the process)."""
    directory = Path(directory)
    nodeids, dumps = set(), []
    for listed in directory.glob("timeouts-*"):
        nodeids.update(line for line in listed.read_text(encoding="utf-8").splitlines() if line)
    for dump in sorted(directory.glob("backstop-*")):
        text = dump.read_text(encoding="utf-8", errors="replace")
        armed = directory / ("armed-" + dump.name.removeprefix("backstop-"))
        nodeid = armed.read_text(encoding="utf-8").strip() if armed.exists() else ""
        if text and nodeid:
            nodeids.add(nodeid)
            dumps.append(text)
    return sorted(nodeids), dumps


def flaky_only(failed, timed_out, labels, maxfail):
    """True when every failure is FLAKY, none timed out and --maxfail did not cut the run short."""
    flaky = [line for line in labels if line.startswith("FLAKY ")]
    stopped = bool(maxfail) and len(failed) + len(timed_out) >= maxfail
    return bool(failed) and not timed_out and not stopped and len(flaky) == len(failed)
