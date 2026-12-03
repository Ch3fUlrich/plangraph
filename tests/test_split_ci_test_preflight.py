from pathlib import Path
import json
import shutil
import subprocess
import types
import pytest
from test_preflight import preflight, repo, fake_runner


@pytest.fixture(autouse=True)
def fixed_build_placement(monkeypatch, tmp_path_factory):
    """Answer `pg-spawnd host build-target` with a fixed placement on no mount.

    The preflight asks the installed Rust projection where to build; no test in this file may
    depend on which pg-spawnd a host has installed. host_ready_source gets its own copy of the
    subprocess module whose run answers that one command, so the tests that patch the shared
    subprocess.run still see only their own calls."""
    from plangraph.spawner import host_ready_source as source
    reply = json.dumps({"schema": 1, "primary": str(tmp_path_factory.mktemp("probe") / "cargo-target"),
                        "skipped": [], "mount": None, "device": 1, "inode": 1, "samples": [],
                        "free_bytes": 1 << 40, "total_bytes": 1 << 40})
    real_run = subprocess.run

    def run(argv, *args, **kwargs):
        if list(argv[1:3]) == ["host", "build-target"]:
            return subprocess.CompletedProcess(argv, 0, reply, "")
        return real_run(argv, *args, **kwargs)

    probe = types.ModuleType("subprocess")
    probe.__dict__.update(vars(subprocess), run=run)
    monkeypatch.setattr(source, "subprocess", probe)

@pytest.mark.parametrize("command,family", [
    (["cargo", "clippy"], "rust"), (["cargo", "test"], "rust"),
    (["python3", "affected_tests.py"], "tests")])
def test_slow_passing_check(repo, monkeypatch, capsys, command, family):
    (repo / "rust").mkdir()
    # Scale seconds by 1/1000: the fake command outlives the old 60 s limit.
    monkeypatch.setattr(preflight, "CHECK_TIMEOUT", 0.06)
    monkeypatch.setattr(preflight, "RUST_TIMEOUT", 0.6)
    monkeypatch.setattr(preflight, "host_load", lambda: (0.0, 32))   # the bound scales with load
    monkeypatch.setattr(preflight, "TEST_TIMEOUT", 0.9)
    real_subprocess = subprocess.run
    original = preflight.run

    def sleeping_check(argv, **kwargs):
        import sys
        assert kwargs["timeout"] == (0.6 if family == "rust" else 0.9)
        # Rust checks run from repo/rust, so a relative interpreter path breaks.
        return real_subprocess([str(Path(sys.executable).resolve()), "-c",
                                "import time; time.sleep(0.12)"],
                               **kwargs)

    def run(argv, cwd, env):
        if argv[:2] == command or (family == "tests" and
                                  Path(argv[1]).name == "affected_tests.py"):
            return original(command, cwd, env)
        return 0, ""

    monkeypatch.setattr(preflight.subprocess, "run", sleeping_check)
    monkeypatch.setattr(preflight, "run_test_process", sleeping_check)
    monkeypatch.setattr(preflight, "run", run)
    def detach_test_environment(root, env, *, timeout):
        assert timeout == 0.06
        return env

    monkeypatch.setattr(preflight, "test_environment", detach_test_environment)
    monkeypatch.setattr(preflight, "test_baseline", lambda root, base: base)
    monkeypatch.setattr(preflight, "rust_commands",
                        lambda *args: [command] if family == "rust" else [])
    assert preflight.main(["--base", "HEAD"], repo) == 0
    assert f"PASS {family} " in capsys.readouterr().out


def test_missing_rust_baseline(repo, monkeypatch, capsys):
    fake_runner(monkeypatch)
    assert preflight.main(["--base", "missing", "--fast"], repo) == 0
    assert "rust: SKIP: revision baseline unavailable" in capsys.readouterr().out


def test_summary_is_immediate(repo, monkeypatch, capsys):
    def run(command, cwd, env):
        if Path(command[1]).name == "check_file_size.py":
            assert "SKIP scrub " in capsys.readouterr().out
        return 0, ""

    monkeypatch.setattr(preflight, "run", run)
    assert preflight.main(["--base", "HEAD", "--fast"], repo) == 0


@pytest.mark.parametrize('source', ['venv', 'configured', 'path'])
def test_python_interpreter_order(tmp_path, monkeypatch, source):
    import runpy
    configured = tmp_path / 'configured-python'
    monkeypatch.setenv('PREFLIGHT_PYTHON', str(configured))
    env_python = tmp_path / '.venv/bin/python'
    if source == 'venv':
        env_python.parent.mkdir(parents=True)
        env_python.touch()
    elif source == 'path':
        monkeypatch.delenv('PREFLIGHT_PYTHON')
    expected = str(env_python if source == 'venv' else configured) if source != 'path' else shutil.which('python3') or 'python3'
    hook = runpy.run_path(str(Path(preflight.__file__).with_name('hooks') / 'pre-push'))
    assert preflight.python_interpreter(tmp_path) == expected
    assert hook['python_interpreter'](tmp_path) == expected
    calls = fake_runner(monkeypatch)
    assert preflight.main(['--base', 'HEAD', '--fast'], tmp_path) == 0
    assert all(command[0] == expected for command, _, _ in calls)


def test_shared_manifest_selects_only_workspace_members(repo, monkeypatch):
    rust = repo / 'rust'
    for directory, name in [('one', 'one'), ('worker', 'pg-worker')]:
        crate = rust / directory
        crate.mkdir(parents=True)
        (crate / 'Cargo.toml').write_text('[package]\nname = "' + name + '"\n')
    (rust / 'Cargo.toml').write_text('[workspace]\nmembers = ["one"]\n')
    subprocess.run(['git', 'add', '.'], cwd=repo, check=True)
    subprocess.run(['git', '-c', 'user.name=Test', '-c', 'user.email=test@example.invalid',
                    'commit', '-qm', 'workspace'], cwd=repo, check=True)
    monkeypatch.setattr(preflight.shutil, 'which', lambda _: '/fake/cargo')
    commands = preflight.rust_commands(repo, 'HEAD~1', 'HEAD')
    assert commands[2] == ['cargo', 'test', '-p', 'one']

def test_local_tests_use_main_while_policy_keeps_push_base(repo, monkeypatch):
    subprocess.run(['git', 'update-ref', 'refs/remotes/origin/main', 'HEAD'], cwd=repo, check=True)
    calls = fake_runner(monkeypatch)
    assert preflight.main(['--base', 'HEAD'], repo) == 0
    tests = next(cmd for cmd, _, _ in calls if Path(cmd[1]).name == 'affected_tests.py')
    assert tests[tests.index('--base') + 1] == 'origin/main'
    assert '--local' in tests and '--files-only' in tests
    assert all(env['FILESIZE_REQUIRE_BASE'] == 'origin/main' for cmd, _, env in calls
               if Path(cmd[1]).name == 'check_file_size.py')


@pytest.mark.parametrize('own_workspace', [False, True])
def test_worker_only_preflight_runs_own_manifest(repo, monkeypatch, own_workspace):
    rust = repo / 'rust'
    worker = rust / 'worker'
    (worker / 'src').mkdir(parents=True)
    (rust / 'Cargo.toml').write_text(
        '[workspace]\nmembers = []\nexclude = ["worker"]\n')
    (worker / 'Cargo.toml').write_text(
        '[package]\nname = "pg-worker"\n' + ('[workspace]\n' if own_workspace else ''))
    subprocess.run(['git', 'add', '.'], cwd=repo, check=True)
    subprocess.run(['git', '-c', 'user.name=Test', '-c', 'user.email=test@example.invalid',
                    'commit', '-qm', 'worker manifest'], cwd=repo, check=True)
    (worker / 'src/lib.rs').write_text('// worker-only change\n')
    subprocess.run(['git', 'add', '.'], cwd=repo, check=True)
    subprocess.run(['git', '-c', 'user.name=Test', '-c', 'user.email=test@example.invalid',
                    'commit', '-qm', 'worker source'], cwd=repo, check=True)
    monkeypatch.setattr(preflight.shutil, 'which', lambda *a, **kw: '/fake/cargo')
    calls = fake_runner(monkeypatch)
    assert preflight.main(['--base', 'HEAD~1', '--fast'], repo) == 0
    # The policy step's one pg-policy build runs from the checkout root, not rust/.
    cargo = [(cmd, cwd) for cmd, cwd, _ in calls if cmd[0] == 'cargo' and cwd == rust]
    target = ['--manifest-path', str(worker / 'Cargo.toml')]
    assert cargo == [(cmd, rust) for cmd in [
        ['cargo', 'fmt', *target, '--check'],
        ['cargo', 'clippy', *target, '--all-targets', '--', '-D', 'warnings'],
        ['cargo', 'test', '--no-fail-fast', *target, '--lib', '--bins']]]
