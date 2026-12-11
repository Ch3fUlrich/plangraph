#!/usr/bin/env python3
"""Blocking local CI policy, Rust and affected-test preflight."""
import argparse
from contextlib import ExitStack, suppress
import importlib.util
import json
import math
import os
import re
import shlex
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time
import tomllib

sys.path.insert(0, str(Path(__file__).resolve().parent))
from ci_select import MAX_RUST_TIMEOUT, RUST_TIMEOUT, host_busy_reason, host_load, nextest_hangs, planned_test_binaries, running_test_binary, rust_bound
from pgtest import (cargo_path, nextest_policy_error,
                    run_test_process as run_bounded_test, selected_count, test_environment)

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'src'))
from plangraph.spawner.host_ready import (_cargo_lease_for, cargo_build, cargo_child_env, cargo_lease, cargo_target_cap_gb,
                                          disk_free_gb, prune_stale_private_targets, reclaim_cargo_target,
                                          running_disk_refusal, shared_cargo_target)
from plangraph.spawner.host_ready_source import CARGO_BUILD, build_parent, cargo_artifact, check_build_pin, policy_artifact
from plangraph.spawner.overflow import available_memory_mb

CHECK_TIMEOUT = 60
MIN_BUILD_JOBS = 4
# Leave room for pytest to report a 300 s phase timeout, its 60 s backstop, and cleanup.
TEST_TIMEOUT = 420
# Callers without file-only selection can scale the bound for larger test sets.
TEST_PER_PATH_TIMEOUT = 2
MAX_TEST_TIMEOUT = 1200
# Cap xdist by available memory as well as cores on both Linux and Windows.
TEST_WORKER_GIB = 2
MAX_TEST_WORKERS = 16


def affected_workers(env=None, cores=None, memory_mb=None):
    configured = (env if env is not None else os.environ).get("PREFLIGHT_TEST_WORKERS", "")
    try:
        if int(configured) > 0:
            return int(configured)
    except ValueError:
        pass
    cores = cores if cores is not None else (os.cpu_count() or 2)
    try:
        by_mem = int((memory_mb or available_memory_mb)() // (TEST_WORKER_GIB * 1024))
    except (OSError, ValueError):
        by_mem = cores
    return max(2, min(cores // 2, by_mem, MAX_TEST_WORKERS))


def is_affected_step(command):
    return len(command) > 1 and Path(command[1]).name == "affected_tests.py"


def planned_tests(command, cwd, env):
    """Test paths the selector plans for this real (--run) command, else None."""
    if "--run" not in command:
        return None
    try:
        done = subprocess.run([part for part in command if part != "--run"], cwd=cwd, env=env, text=True,
                              capture_output=True, timeout=CHECK_TIMEOUT)
        paths = json.loads(done.stdout.splitlines()[0])["tests"]
    except (OSError, subprocess.SubprocessError, ValueError, KeyError, IndexError, TypeError):
        return None
    return paths if not done.returncode and isinstance(paths, list) else None


def scaled_test_timeout(count):
    if count is None:
        return TEST_TIMEOUT
    return min(MAX_TEST_TIMEOUT, max(TEST_TIMEOUT, count * TEST_PER_PATH_TIMEOUT))


def build_jobs(env, cores, load):
    """CARGO_BUILD_JOBS: the configured positive value, else the free cores, floor MIN_BUILD_JOBS."""
    configured = env.get("CARGO_BUILD_JOBS", "")
    if configured.isascii() and configured.isdigit() and int(configured) > 0:
        return int(configured)
    if configured:
        return MIN_BUILD_JOBS
    return max(MIN_BUILD_JOBS, min(cores, int(cores - load)))


def check_timeout(command, cwd=None, env=None):
    if command[:2] in (["cargo", "clippy"], ["cargo", "test"], ["cargo", "build"], ["cargo", "nextest"]):
        load, cores = host_load()
        return rust_bound(planned_test_binaries([command], cwd or Path.cwd()), load, cores, floor=RUST_TIMEOUT)
    if is_affected_step(command):
        if "--files-only" in command:
            return TEST_TIMEOUT
        paths = planned_tests(command, cwd, env)
        return scaled_test_timeout(len(paths) if paths is not None else None)
    return CHECK_TIMEOUT


class SkipFamily(ValueError):
    """A check has no usable revision baseline."""


class FailFamily(ValueError):
    """A check cannot run because a required tool is missing."""


def run_test_process(command, **kwargs):
    return run_bounded_test(command, taskkill_timeout=CHECK_TIMEOUT, **kwargs)


def run(command, cwd, env):
    timeout = check_timeout(command, cwd, env)
    try:
        nextest = command[:3] == ["cargo", "nextest", "run"]
        runner = run_test_process if nextest or is_affected_step(command) else subprocess.run
        result = runner(command, cwd=cwd, env=env, text=True,
                                stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                timeout=timeout)
        hangs = "".join(f"HUNG {binary}::{test}\n" for binary, test in nextest_hangs(result.stdout)) if nextest else ""
        return result.returncode, hangs + result.stdout
    except subprocess.TimeoutExpired as exc:
        if is_affected_step(command):
            # A timeout on a loaded host is no verdict on the tests: the reason line lets the
            # dispatcher retry once on another host.
            busy = host_busy_reason(*host_load())
            return 1, (f"tests: affected-tests step exceeded its {timeout} second bound "
                       f"({selected_count(exc.stdout)} selected test paths)\n"
                       + (json.dumps(busy) + "\n" if busy else ""))
        binary = running_test_binary(exc.stdout)
        named = f" (running test binary: {binary})" if binary else ""
        return 1, f"check exceeded {timeout} second timeout{named}\n"
    except OSError as exc:
        return 1, f"unable to start check: {type(exc).__name__}\n"


def rust_execution_commands(commands, config, lane):
    """Run selected libtest cases with the repository's nextest deadline."""
    if not config.is_file():
        return [c for c in commands if not lane or c[1] in ("fmt", "clippy")]
    try:
        if error := nextest_policy_error(config.read_text()):
            raise FailFamily(error)
    except tomllib.TOMLDecodeError as exc:
        raise FailFamily(f"invalid nextest config: {exc}") from exc
    if lane:  # a push runs formatting and lints; Rust tests run on a build host or in CI
        return [c for c in commands if c[1] in ("fmt", "clippy")]
    nextest = ["cargo", "nextest", "run", "--config-file", str(config), "--profile", "default",
               "--no-fail-fast", "--no-tests=warn", "--color", "never"]
    return [nextest + c[2:] if c[:2] == ["cargo", "test"] and "--doc" not in c else c for c in commands]


def with_no_fail_fast(command):
    """cargo test stops at the first failing binary unless told not to: every binary runs in one pass."""
    if command[:2] == ["cargo", "test"] and "--no-fail-fast" not in command:
        return command[:2] + ["--no-fail-fast"] + command[2:]
    return command


def failing_tests(output):
    """Ids of every test cargo reported as FAILED, in order, without repeats."""
    ids = re.findall(r"^test (\S+) \.\.\. FAILED$", output, re.M)
    return list(dict.fromkeys(ids))


def first_error(output):
    lines = [line.strip() for line in output.splitlines() if line.strip()]
    marked = [line for line in lines if re.search(r"FAIL|error|exceeded", line, re.I)]
    return (marked or lines or ["no output"])[0]


def rust_path_dependencies(manifest, data, workspace_dir, workspace):
    """Resolve normal, dev, build and target-specific Cargo path dependencies."""
    dependencies = set()
    sections = [data, *data.get('target', {}).values()]
    for section in sections:
        for kind in ('dependencies', 'dev-dependencies', 'build-dependencies'):
            for name, dependency in section.get(kind, {}).items():
                if not isinstance(dependency, dict):
                    continue
                directory = manifest.parent
                if dependency.get('workspace'):
                    dependency = (workspace or {}).get('dependencies', {}).get(name, {})
                    directory = workspace_dir
                if isinstance(dependency, dict) and 'path' in dependency:
                    dependencies.add((directory / dependency['path']).resolve())
    return dependencies


def changed_paths(root, base, head):
    """List changed paths relative to the merge base used by preflight."""
    try:
        return subprocess.check_output(
            ["git", "diff", "--name-only", "--no-renames", f"{base}...{head}"],
            cwd=root, text=True, stderr=subprocess.DEVNULL,
            timeout=CHECK_TIMEOUT).splitlines()
    except subprocess.CalledProcessError as exc:
        raise SkipFamily("revision baseline unavailable or no merge-base") from exc


def changed_rust_paths(root, base, head):
    """List changed sources and configuration owned by the Rust check family."""
    return [p for p in changed_paths(root, base, head)
            if p.startswith("rust/") or p == "rust-toolchain.toml"]


def brief_test_files(root, paths):
    """Find tracked Python and Rust test files naming a supplied path or stem."""
    needles = {needle for path in paths for needle in (path, Path(path).stem) if needle}
    if not needles:
        return []
    expressions = [arg for needle in sorted(needles) for arg in ("-e", needle)]
    result = subprocess.run(
        ["git", "grep", "-lzF", *expressions, "--", ":(glob)rust/**/tests/**/*.rs",
         ":(glob)tests/**/*.py"],
        cwd=root, capture_output=True, timeout=CHECK_TIMEOUT)
    if result.returncode not in (0, 1):
        raise FailFamily("cannot find test files naming the supplied paths")
    return sorted(os.fsdecode(path) for path in result.stdout.split(b"\0") if path)


def require_brief_test_files(required, listed):
    """Refuse a brief that omits a required test file, listing all omissions."""
    missing = sorted(set(required) - set(listed))
    if missing:
        raise FailFamily(f"missing required test files: {', '.join(missing)}")


def brief_tests_command(root, argv):
    """Print the required test paths, or check a previously rendered JSON list."""
    parser = argparse.ArgumentParser(prog="plangraph brief-tests")
    parser.add_argument("--check", type=Path, metavar="LIST")
    parser.add_argument("--root", type=Path, default=root)
    parser.add_argument("paths", nargs="+")
    args = parser.parse_args(argv)
    try:
        required = brief_test_files(args.root, args.paths)
        if args.check is not None:
            listed = json.loads(args.check.read_text(encoding="utf-8"))
            if not isinstance(listed, list) or not all(isinstance(path, str) for path in listed):
                raise FailFamily("the test list must be a JSON array of path strings")
            require_brief_test_files(required, listed)
        print(json.dumps(required))
    except (FailFamily, ValueError, OSError, subprocess.SubprocessError) as exc:
        print(str(exc), file=sys.stderr)
        return 2
    return 0


def rust_tool_test_commands(paths, manifests, standalone):
    """Build test commands for referenced targets, using the package for nested sources."""
    by_owner = {}
    for name in paths:
        owner = "/".join(name.split("/")[:2])
        by_owner.setdefault(owner, set()).add(Path(name).relative_to(Path(owner) / "tests"))
    commands = []
    for owner, tests in sorted(by_owner.items()):
        if owner in manifests:
            package = ["-p", manifests[owner]]
        elif owner in standalone:
            package = ["--manifest-path", str(standalone[owner])]
        else:
            raise FailFamily(f"cannot find the Cargo package owning {owner}/tests")
        if any(test.parent != Path(".") for test in tests):
            commands.append(["cargo", "test", *package])
        else:
            commands.extend(["cargo", "test", *package, "--test", test.stem]
                            for test in sorted(tests))
    return commands


def rust_commands(root, base, head, env=None, doctests=False):
    root = root.resolve()
    changed = changed_rust_paths(root, base, head)
    referenced = []
    if not changed:
        python_tools = [path for path in changed_paths(root, base, head) if path.endswith(".py")]
        referenced = [path for path in brief_test_files(root, python_tools) if path.endswith(".rs")]
        if not referenced:
            raise SkipFamily("no rust changes")
    if "rust/.config/nextest.toml" in changed and not (root / "rust/.config/nextest.toml").is_file():
        raise FailFamily("cannot remove the shared nextest deadline config")
    available = shutil.which("cargo") if env is None else shutil.which("cargo", path=env.get('PATH', ''))
    if not available:
        raise FailFamily("CARGO FAIL: cargo is required for Rust checks")
    workspace_file = root / 'rust/Cargo.toml'
    workspace_data = tomllib.loads(workspace_file.read_text()) if workspace_file.is_file() else {}
    workspace = workspace_data.get('workspace')
    members = {workspace_file.parent.resolve()} if 'package' in workspace_data else set()
    if workspace is not None:
        members.update(path.resolve() for pattern in workspace.get('members', [])
                   for path in (root / 'rust').glob(pattern)
                   if not any(path.relative_to(root / 'rust').match(excluded)
                              for excluded in workspace.get('exclude', [])))
    manifests, standalone, crates, libraries = {}, {}, {}, set()
    for manifest in (root / "rust").rglob("Cargo.toml"):
        if "target" in manifest.parts:
            continue
        data = tomllib.loads(manifest.read_text())
        owner = manifest.parent.relative_to(root).as_posix()
        if workspace is not None and manifest.parent not in members:
            # Excluded packages can stand alone without a [workspace] table.
            if "package" not in data:
                continue
            standalone[owner] = manifest
        elif "package" in data:
            manifests[owner] = data["package"]["name"]
            if "lib" in data or (data["package"].get("autolib", True) and (manifest.parent / "src/lib.rs").is_file()):
                libraries.add(owner)
        else:
            continue
        crates[owner] = rust_path_dependencies(
            manifest, data, manifest.parent if owner in standalone else workspace_file.parent,
            data.get('workspace') if owner in standalone else workspace)
    if referenced:
        return rust_tool_test_commands(referenced, manifests, standalone)
    selected = set()
    for path in changed:
        owners = [p for p in crates if path.startswith(p + "/")]
        selected.update([max(owners, key=len)] if owners else manifests)
    # A changed dependency requires checking every consumer, across workspaces.
    while True:
        directories = {root / owner for owner in selected}
        dependents = {owner for owner, deps in crates.items() if deps & directories}
        if dependents <= selected:
            break
        selected.update(dependents)
    packages = [arg for p in sorted(selected & manifests.keys()) for arg in ("-p", manifests[p])]
    commands = ([["cargo", "fmt", "--check"],
                 ["cargo", "clippy", *packages, "--all-targets", "--", "-D", "warnings"],
                 ["cargo", "test", *packages]] if packages else [])
    if doctests and (docs := [arg for p in sorted(selected & libraries) for arg in ("-p", manifests[p])]):
        commands.append(["cargo", "test", "--doc", *docs])
    for owner in sorted(selected & standalone.keys()):
        target = ["--manifest-path", str(standalone[owner])]
        if owner == 'rust/spikes/temporal-spike':
            commands.append(["cargo", "test", *target, "--test", "replay"])
        else:
            # Worker integration tests require a real Temporal server/CLI. CI
            # supplies those through ci-temporal; local checks stay offline.
            tests = ["--lib", "--bins"] if owner == 'rust/worker' else []
            commands += [["cargo", "fmt", *target, "--check"],
                         ["cargo", "clippy", *target, "--all-targets", "--", "-D", "warnings"],
                         ["cargo", "test", *target, *tests]]
    return commands


PROST_LOCK_MARKERS = ('name = "prost-build"', 'name = "prost-wkt-types"')


def needs_protoc(root, commands):
    """True when a cargo build or test targets a manifest whose lock pulls a protobuf build script."""
    for command in commands:
        if command[0] != 'cargo' or command[1:2] == ['fmt']:
            continue
        manifest = (Path(command[command.index('--manifest-path') + 1]) if '--manifest-path' in command
                    else Path(root) / 'rust/Cargo.toml')
        lock = manifest.parent / 'Cargo.lock'
        if lock.is_file() and any(marker in lock.read_text() for marker in PROST_LOCK_MARKERS):
            return True
    return False


def require_protoc(root, commands, env):
    """Resolve protoc (PROTOC, ~/.local/bin, PATH) into env, or fail in a second: a detached unit's PATH
    lacks ~/.local/bin and the build script would fail only after minutes of compiling."""
    if not needs_protoc(root, commands):
        return
    given = env.get('PROTOC')
    if given:
        # Cargo runs in rust/: a relative path is taken from there, a bare name from the child's PATH.
        if '/' in given:
            resolved = Path(given) if Path(given).is_absolute() else Path(root) / 'rust' / given
            found = str(resolved) if resolved.is_file() and os.access(resolved, os.X_OK) else None
        else:
            # Relative and empty PATH entries mean the Cargo working directory, not ours; an
            # explicitly empty PATH is one such entry.
            cargo_path = os.pathsep.join(
                entry if entry and os.path.isabs(entry) else str(Path(root) / 'rust' / entry)
                for entry in env['PATH'].split(os.pathsep)) if 'PATH' in env else None
            found = shutil.which(given, path=cargo_path)
        if not found:
            raise FailFamily(f"PROTOC={given} is not an executable file: fix or unset PROTOC")
        env['PROTOC'] = found
        return
    local = Path.home() / '.local/bin/protoc'
    found = str(local) if local.is_file() and os.access(local, os.X_OK) else shutil.which('protoc', path=env.get('PATH', ''))
    if not found:
        raise FailFamily("protoc not found: set PROTOC, or install it in ~/.local/bin or on PATH "
                         "(a detached systemd-run unit needs the login PATH)")
    env['PROTOC'] = found


def python_interpreter(root):
    """Prefer this checkout's venv, then PREFLIGHT_PYTHON, then PATH python3."""
    root = Path(root)
    for relative in ('.venv/bin/python', '.venv/Scripts/python.exe'):
        candidate = root / relative
        if candidate.is_file():
            return str(candidate.absolute())
    configured = os.environ.get('PREFLIGHT_PYTHON')
    return str(Path(configured).expanduser().absolute()) if configured else shutil.which('python3') or 'python3'

def test_baseline(root, fallback):
    """Local tests cover this branch's changes, excluding inherited upstream commits."""
    try:
        subprocess.check_output(['git', 'rev-parse', '--verify', 'origin/main^{commit}'],
                                cwd=root, stderr=subprocess.DEVNULL, timeout=CHECK_TIMEOUT)
    except (OSError, subprocess.SubprocessError):
        return fallback
    return 'origin/main'


# A private build target needs sccache to avoid a cold build past RUST_TIMEOUT.
MIN_FREE_GB_DEFAULT = "20"
PRIVATE_TARGET_PREFIX = "preflight-cargo-"
STALE_TARGET_SECONDS = 12 * 3600


def prune_stale_targets(parent, now=None):
    prune_stale_private_targets(parent, PRIVATE_TARGET_PREFIX, STALE_TARGET_SECONDS, now)


def private_rust_target(parent, cleanup):
    pin = CARGO_BUILD.get()
    if pin and pin["mount"]:
        check_build_pin(pin)
        if cleanup.parent_fd is None:
            cleanup.parent_fd = cleanup.resources.enter_context(build_parent(pin, parent))
        anchored = Path("/proc/self/fd") / str(cleanup.parent_fd)
        name = Path(tempfile.mkdtemp(prefix=PRIVATE_TARGET_PREFIX, dir=anchored)).name
        cleanup.resources.callback(remove_private_target, cleanup.parent_fd, name, pin)
        return str(parent / name)
    parent.mkdir(parents=True, exist_ok=True)
    private = tempfile.mkdtemp(prefix=PRIVATE_TARGET_PREFIX, dir=parent)
    cleanup.append(private)
    return private


def rust_compile_failure(command, output):
    if command[0] != "cargo":
        return False
    if command[1] in {"test", "nextest"}:
        return bool(re.search(r"^error: could not compile\b", output, re.M))
    return command[1] in {"build", "check", "clippy"} and bool(
        re.search(r"^error(?:\[E\d+\])?: ", output, re.M))


def rust_target_env(env, cleanup):
    """Return env for the Rust family: private target when sccache is present and disk allows.

    cleanup is a list that receives the private directory so the caller removes it.
    Never raises: any problem falls back to the shared target. An inherited
    RUSTC_WRAPPER is never replaced.
    """
    out = dict(env)
    if not env.get("SCCACHE_DIR"):
        if wrapper := env.get("RUSTC_WRAPPER"):
            print(f"rust: shared CARGO_TARGET_DIR (RUSTC_WRAPPER={wrapper} is not sccache)", flush=True)
        elif env.get("PLANGRAPH_SCCACHE"):
            print("rust: shared CARGO_TARGET_DIR (configured PLANGRAPH_SCCACHE not found, no sccache)", flush=True)
        else:
            print("rust: shared CARGO_TARGET_DIR (no sccache; a private target would be cold)", flush=True)
        return out
    raw = env.get("PLANGRAPH_PREFLIGHT_MIN_FREE_GB", MIN_FREE_GB_DEFAULT)
    try:
        try:
            need = float(raw)
        except ValueError:
            need = float("nan")
        if not math.isfinite(need) or need < 0:
            raise ValueError(f"invalid PLANGRAPH_PREFLIGHT_MIN_FREE_GB={raw!r}")
        primary_parent = shared_cargo_target().parent
        parent = Path(env.get("PLANGRAPH_PREFLIGHT_RUN_DIR") or primary_parent).expanduser()
        pin = CARGO_BUILD.get()
        mounted = pin and pin["mount"]
        if mounted and parent.resolve() != primary_parent:
            raise ValueError("preflight directory is outside the admitted work mount")
        probe = parent
        while not probe.exists() and probe.parent != probe:
            probe = probe.parent
        free = disk_free_gb(probe)
        if free is None:
            print("rust: shared CARGO_TARGET_DIR (free disk unknown)", flush=True)
        elif free < need:
            print(f"rust: shared CARGO_TARGET_DIR (free {free:.1f} GB < {need:g} GB)", flush=True)
        else:
            if not mounted:
                prune_stale_targets(parent)
            out["CARGO_TARGET_DIR"] = private_rust_target(primary_parent if mounted else parent, cleanup)
            out["CARGO_BUILD_BUILD_DIR"] = out["CARGO_TARGET_DIR"]
    except (OSError, ValueError, TypeError, RuntimeError) as exc:
        print(f"rust: shared CARGO_TARGET_DIR ({exc})", flush=True)
    return out


def policy_build_command(root):
    """The one build of pg-policy: the policy step runs this binary, never a cold cargo run."""
    manifest = Path(root) / 'rust/Cargo.toml'
    if not manifest.is_file():
        return None
    return ['cargo', 'build', '--quiet', '--locked', '--message-format=json',
            '--manifest-path', str(manifest), '-p', 'pg-policy']


def policy_target(root, target=None):
    """A Cargo target of its own for pg-policy, inside the shared target and keyed by what the binary is built from.

    target/debug/pg-policy of the shared target is one file that any checkout's build may replace, so a
    checkout's own artifact cannot be told from another's there. Equal sources share one directory
    (a warm build for every later clone); different sources never do."""
    import hashlib
    rust, digest = Path(root) / 'rust', hashlib.sha256()
    crate = rust / 'pg-policy'
    # Build output under the crate is not source; the exclusion is relative to the crate, so a
    # checkout that lives under a directory named target still hashes its sources.
    names = sorted(p for p in crate.rglob('*')
                   if p.is_file() and 'target' not in p.relative_to(crate).parts)
    names += [p for p in (rust / 'Cargo.toml', rust / 'Cargo.lock', Path(root) / 'rust-toolchain.toml',
                          rust / 'rust-toolchain.toml') if p.is_file()]
    for path in names:
        digest.update(path.relative_to(root).as_posix().encode() + b'\0' + path.read_bytes() + b'\0')
    return (target or shared_cargo_target()) / 'policy-bin' / digest.hexdigest()[:16]


def policy_cached_executable(keydir):
    executable = keydir / "debug" / ("pg-policy.exe" if os.name == "nt" else "pg-policy")
    return executable if executable.is_file() and os.access(executable, os.X_OK) else None


def compile_policy(root, env, keydir):
    target = str(keydir)
    code, output = run(policy_build_command(root), root,
                       dict(env, CARGO_TARGET_DIR=target, CARGO_BUILD_BUILD_DIR=target))
    executable, text = policy_artifact(output)
    return code, text, executable


def stage_binary(executable, cleanup, prefix='preflight-policy-'):
    private = tempfile.mkdtemp(prefix=prefix)
    cleanup.append(private)
    return shutil.copy2(executable, Path(private) / Path(executable).name)


stage_policy_binary = stage_binary


def reuse_policy(root, cleanup):
    """Stage a policy executable keyed by the exact sources while holding its read lease."""
    try:
        with cargo_lease(wait=0.0):
            if executable := policy_cached_executable(policy_target(root)):
                return stage_policy_binary(executable, cleanup)
    except OSError:
        pass
    return None


def build_policy(root, env, cleanup):
    """Build pg-policy and stage this checkout's own artifact while the shared lease is held.

    The build target is keyed by the sources (policy_target), so no other checkout's build can
    replace this artifact, and cleanup needs the exclusive lease, so the copy happens before release.
    Returns (code, text, staged binary or None); an unusable lease is a failed build named in the
    text, so the independent policy checks still run."""
    try:
        lease = cargo_lease()
    except OSError as exc:
        return 1, f'cargo lease unavailable: {type(exc).__name__}: {exc}\n', None
    with lease:
        refusal = running_disk_refusal(root)
        if refusal:
            return 1, refusal + '\n', None
        keydir = policy_target(root)
        code, text, executable = compile_policy(root, env, keydir)
        binary = None
        if not code:
            try:
                binary = stage_policy_binary(executable, cleanup) if executable else None
            except OSError:
                binary = None
            try:
                os.utime(keydir)  # a reused key stays newer than the prune window
            except OSError:
                pass
            if binary is None:
                code, text = 1, text + 'pg-policy build reported no usable executable\n'
        refusal = running_disk_refusal(root)
        if refusal:
            return 1, text + refusal + '\n', None
        return code, text, binary


# A live build holds a shared lease on the target; trimming waits this long, then skips.
TRIM_WAIT_SECONDS = 5.0


def trim_shared_target(root):
    """Before any build: cap the shared target and prune its old cli-tests builds (LE-PUSH-WARM-TARGET-UNCAPPED)."""
    target = shared_cargo_target()
    try:
        if target.exists():
            reclaim_cargo_target(target, cargo_target_cap_gb(), root,
                                 wait=TRIM_WAIT_SECONDS, identified=True)
    except (OSError, ValueError) as exc:
        print(f"cargo target trim skipped: {exc}", flush=True)


class CleanupPaths(list):
    def __init__(self, resources):
        super().__init__()
        self.resources, self.parent_fd = resources, None


def remove_private_target(fd, name, pin):
    with suppress(OSError):
        check_build_pin(pin)
        shutil.rmtree(name, dir_fd=fd, ignore_errors=True)


def main(argv=None, root=None):
    token = CARGO_BUILD.set(CARGO_BUILD.get())
    with ExitStack() as resources:
        cleanup = CleanupPaths(resources)
        try:
            return _main(argv, root, cleanup)
        finally:
            for path in cleanup:
                shutil.rmtree(path, ignore_errors=True)
            CARGO_BUILD.reset(token)


def _main(argv, root, cleanup):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base", default="origin/main")
    parser.add_argument("--head", default="HEAD")
    parser.add_argument("--scrub-base", help="scrub range start when affected tests use a nearer base")
    parser.add_argument("--fast", action="store_true")
    parser.add_argument("--lane", action="store_true",
                        help="push-gate mode: scrub, policy, skill lint and selected Rust checks; skip affected pytest")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--keep-going", action="store_true", help="default behaviour")
    mode.add_argument("--fail-fast", action="store_true")
    args = parser.parse_args(argv)
    try:
        pin = cargo_build()
        CARGO_BUILD.set(pin)
        check_build_pin(pin)
    except OSError as error:
        print(error, flush=True)
        return 1
    root = Path(root or Path(__file__).resolve().parent.parent)
    interpreter = python_interpreter(root)
    print(f"preflight Python: {interpreter}", flush=True)
    tools = Path(os.environ.get("PREFLIGHT_TOOLS_DIR", Path(__file__).resolve().parent))
    policy_base = test_baseline(root, args.base)
    policy_bases = dict(FILESIZE_REQUIRE_BASE=policy_base, NEWCODE_BASE=policy_base,
                        CHANGELOG_BASE=policy_base)
    load, cores = host_load()
    env = dict(os.environ, CARGO_BUILD_JOBS=str(build_jobs(os.environ, cores, load)))
    env['PATH'] = cargo_path(env)
    env = cargo_child_env(env)
    # Nested test repositories own their revision history, not this checkout's base.
    for key in policy_bases:
        env.pop(key, None)
    policy_env = dict(env, **policy_bases)

    def python(name, *extra):
        return [interpreter, str(tools / name), *extra]

    def run_cargo(command, cwd, command_env):
        refusal = running_disk_refusal(root)
        if refusal:
            return 1, refusal + '\n'
        code, output = run(command, cwd, command_env)
        refusal = running_disk_refusal(root)
        return (1, output + refusal + '\n') if refusal else (code, output)

    def invoke(command, cwd, command_env):
        if command[0] != 'cargo':
            return run(command, cwd, command_env)
        # Share the spawner's target, cap checks and cleanup lease.
        try:
            target = Path(command_env["CARGO_TARGET_DIR"])
            lease = (_cargo_lease_for(target, placement=pin)
                     if pin["mount"] and target != Path(pin["primary"]) else cargo_lease())
        except OSError as exc:
            return 1, f'cargo lease unavailable: {type(exc).__name__}: {exc}\n'
        with lease:
            return run_cargo(command, cwd, command_env)

    def build_train_cli(command_env):
        build = ["cargo", "build", "--locked", "--manifest-path", "rust/Cargo.toml",
                 "-p", "plangraph-cli", "--bin", "plangraph", "--message-format=json"]
        print("tests: building plangraph-cli before the affected-test deadline", flush=True)
        try:
            # Keep another managed build from replacing the shared executable before we copy it.
            with cargo_lease(exclusive=True, wait=RUST_TIMEOUT):
                code, output = run_cargo(build, root, command_env)
                executable, output = cargo_artifact(output, "plangraph")
                print(output, end="", flush=True)
                if code or not executable:
                    raise FailFamily("plangraph-cli build did not produce PLANGRAPH_TEST_CLI")
                return stage_binary(executable, cleanup, "preflight-test-cli-")
        except OSError as exc:
            raise FailFamily(f"could not prepare PLANGRAPH_TEST_CLI: {exc}") from exc

    scrub = python("split/scrub_check.py", ".", "--base", args.scrub_base or args.base, "--head", args.head,
                   "--rules", str(tools / "split/manifest.toml"),
                   "--rules", str(tools / "split/scrub_ci.toml"))
    words = os.environ.get("PLANGRAPH_SCRUB_WORDS")
    default_words = Path.home() / ".config/plangraph/scrub-words.txt"
    scrubs = [scrub]
    if "PLANGRAPH_SCRUB_WORDS" in os.environ:
        words = words or str(default_words)
    elif default_words.exists():
        words = str(default_words)
    if words:
        scrub.extend(["--words", words])
    tests = python("affected_tests.py", "--base", test_baseline(root, args.base), "--head", args.head,
                   "--root", str(root), "--files-only", "--local", "--parts-union", "--keep-local-bound", "--run")
    if importlib.util.find_spec("xdist") is not None:
        tests += ["--workers", str(affected_workers())]
    size_options = ["--doc-headroom"] if args.lane else []
    families = [("scrub", scrubs),
                ("policy", [python("check_file_size.py", "--head", args.head, *size_options), python("check_new_code_lang.py", "--head", args.head),
                            python("check_changelog_docs.py", "--head", args.head),
                            python("ci_commit_gate.py", "check", "--base", policy_base,
                                   "--head", args.head),
                            *([python("skill-rules.py", "all")] if args.lane else [])]),
                ("rust", None), ("tests", [] if args.fast or args.lane else [tests])]
    summary, exit_code, stopped, scrub_bad = [], 0, False, False
    try:
        reuse_without_build = (args.lane and policy_build_command(root) is not None
                               and not changed_rust_paths(root, args.scrub_base or args.base, args.head))
    except (SkipFamily, OSError, subprocess.TimeoutExpired):
        reuse_without_build = False
    if not reuse_without_build:
        trim_shared_target(root)
    for family, commands in families:
        start = time.monotonic()
        status = "SKIP"
        if family == "tests" and scrub_bad and not stopped:
            print("tests: SKIP: scrub failed, push is refused anyway", flush=True)
        elif not stopped:
            try:
                if commands is None:
                    rust_base = (args.scrub_base or args.base) if args.lane else args.base
                    config = root / "rust/.config/nextest.toml"
                    commands = rust_commands(root, rust_base, args.head, env, not args.lane and config.is_file())
                    commands = rust_execution_commands(commands, config, args.lane)
                family_env = policy_env if family == "policy" else env
                if family == 'rust':
                    rust_env = env if args.lane else rust_target_env(env, cleanup)
                    print(f"rust CARGO_TARGET_DIR: {rust_env.get('CARGO_TARGET_DIR', root / 'rust/target')}", flush=True)
                    family_env = {key: value for key, value in rust_env.items()
                                  if not key.upper().startswith('GIT_')}
                    require_protoc(root, commands, family_env)
                if family == "tests" and commands:
                    family_env = test_environment(root, env, timeout=CHECK_TIMEOUT)
                failed = []  # policy runs every check and reports all failures
                if family == "policy" and policy_build_command(root):
                    # Outside the per-check bound; a cold compile must not fail a green diff.
                    binary = reuse_policy(root, cleanup) if reuse_without_build else None
                    if binary:
                        print("pg-policy: using current cached executable", flush=True)
                    else:
                        if reuse_without_build:
                            trim_shared_target(root)
                        _, output, binary = build_policy(root, env, cleanup)
                        print(output, end="", flush=True)
                    if binary:
                        family_env = dict(family_env, PG_POLICY_BIN=binary)
                    else:
                        failed.append(("FAIL", "pg-policy build", first_error(output)))
                        commands = [c for c in commands if Path(c[1]).name != "check_new_code_lang.py"]
                if (family == "tests" and commands
                        and (root / "tests/test_hooks_prepush_paths.py").is_file()):
                    selected = planned_tests(tests, root, family_env)
                    if selected is None:
                        raise FailFamily("cannot plan affected tests for the train CLI fixture")
                    if "tests/test_hooks_prepush_paths.py" in selected:
                        family_env = dict(family_env, PLANGRAPH_TEST_CLI=build_train_cli(family_env))
                for command in commands:
                    cwd = root / "rust" if family == "rust" else root
                    command_env = family_env
                    if (family == "rust" and command[1] in {"test", "nextest"}
                            and "--manifest-path" in command
                            and command[command.index("--manifest-path") + 1]
                            == str((root / "rust/worker/Cargo.toml").resolve())
                            and "PG_JAIL_BIN" not in family_env
                            and family_env.get("PG_JAIL", "off") == "off"):
                        # Match rust-worker CI for this test child only.
                        command_env = dict(family_env)
                        command_env.setdefault("PG_JAIL", "off")
                        command_env.setdefault("PG_TEST_ALLOW_UNJAILED", "1")
                    command = with_no_fail_fast(command)
                    if args.lane and family == "rust":
                        print(f"rust: running {shlex.join(command)}", flush=True)
                    code, output = invoke(command, cwd, command_env)
                    if (code and family == "rust" and not args.lane
                            and command_env["CARGO_TARGET_DIR"] == env["CARGO_TARGET_DIR"]
                            and rust_compile_failure(command, output)):
                        try:
                            private = private_rust_target(Path(env["CARGO_TARGET_DIR"]).parent, cleanup)
                        except OSError as exc:
                            print(f"rust: could not allocate a verification target: {exc}", flush=True)
                        else:
                            print(f"rust: {command[1]} failed in the shared target; "
                                  f"verifying in CARGO_TARGET_DIR={private}", flush=True)
                            family_env = dict(family_env, CARGO_TARGET_DIR=private, CARGO_BUILD_BUILD_DIR=private)
                            command_env = dict(command_env, CARGO_TARGET_DIR=private, CARGO_BUILD_BUILD_DIR=private)
                            code, output = invoke(command, cwd, command_env)
                    print(output, end="", flush=True)
                    infra = bool(code and re.search(r"\bHTTP(?:/\d(?:\.\d)?)?\s+5\d\d\b", output, re.I))
                    if infra:
                        print(f"{family}: INFRA HTTP 5xx; rerun once", flush=True)
                        code, output = invoke(command, cwd, command_env)
                        print(output, end="", flush=True)
                        infra = bool(code and re.search(r"\bHTTP(?:/\d(?:\.\d)?)?\s+5\d\d\b", output, re.I))
                    status = "PASS" if not code else ("INFRA" if infra else "FAIL")
                    if code and family in ("policy", "rust"):
                        # Every check of these families runs, and every failure is reported in one pass.
                        name = Path(command[1]).name if family == "policy" else " ".join(command[:2])
                        failed.append((status, name, first_error(output)))
                        failed.extend(("FAIL", "failing test", test_id) for test_id in failing_tests(output)
                                      if family == "rust")
                        continue
                    if code:
                        break
                if failed:
                    status = "FAIL" if any(f[0] == "FAIL" for f in failed) else "INFRA"
                    print(f"{family}: {len(failed)} check(s) failed:", flush=True)
                    for _, name, line in failed:
                        print(f"  {name}: {line}", flush=True)
                if family == "scrub" and not words and status == "PASS":
                    status = "SKIP"
                    print("scrub: private word list missing; public rules passed", flush=True)
            except SkipFamily as exc:
                print(f"{family}: SKIP: {exc}", flush=True)
            except FailFamily as exc:
                status = "FAIL"
                print(str(exc) if str(exc).startswith("CARGO FAIL:") else f"{family}: FAIL: {exc}", flush=True)
            except (OSError, subprocess.CalledProcessError, subprocess.TimeoutExpired, ValueError):
                status = "FAIL"
            if status in {"FAIL", "INFRA"}:
                scrub_bad = scrub_bad or (family == "scrub" and status == "FAIL")
                if status == "FAIL" or exit_code == 1:
                    exit_code = 1
                else:
                    exit_code = 3
                stopped = args.fail_fast
        summary.append(f"{status} {family} {time.monotonic() - start:.3f}")
        print(summary[-1], flush=True)
    if sys.platform.startswith('linux') and shared_cargo_target().is_dir():
        spawnd = shutil.which('pg-spawnd', path=env.get('PATH'))
        if spawnd is None:
            print('cargo post-run trim skipped: pg-spawnd missing on PATH', flush=True)
        else:
            try:
                code, output = run([spawnd, 'host', 'post-run-cargo'], root, env)
                detail = output.strip()
                legacy_usage = code == 2 and detail.startswith("Usage: pg-spawnd host <") and "post-run-cargo" not in detail
                if not legacy_usage:
                    print(f"cargo post-run trim {'skipped' if code else 'result'}: {detail}", flush=True)
            except (OSError, subprocess.SubprocessError) as exc:
                print(f'cargo post-run trim skipped: {exc}', flush=True)
    return exit_code


if __name__ == "__main__":
    if sys.argv[1:2] == ["brief-tests"]:
        sys.exit(brief_tests_command(Path(__file__).resolve().parents[1], sys.argv[2:]))
    sys.exit(main())
