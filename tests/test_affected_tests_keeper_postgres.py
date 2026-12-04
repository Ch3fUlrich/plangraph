"""Changed keeper test files also run on Postgres in the fast checks (LE-KEEPER-TESTS-NEVER-RUN-ON-POSTGRES-BEFORE-CI)."""
import importlib.util
import os
import shlex
import stat
import subprocess
import sys
from pathlib import Path

import pytest


def selector():
    spec = importlib.util.spec_from_file_location(
        "affected_tests_pg", Path(__file__).resolve().parents[1] / "tools/affected_tests.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def stub_bin(tmp_path, log):
    """A directory of fake Postgres tools that log their argv and succeed."""
    directory = tmp_path / "pgbin"
    directory.mkdir()
    for name in ("initdb", "pg_ctl", "createdb", "psql"):
        tool = directory / name
        tool.write_text(f'#!/bin/sh\nprintf "%s\\n" "{name} $*" >> {shlex.quote(str(log))}\n')
        tool.chmod(tool.stat().st_mode | stat.S_IXUSR)
    return directory


def stub_driver(tmp_path, source):
    package = tmp_path / "psycopg"
    package.mkdir()
    (package / "__init__.py").write_text(source)
    (package / "conninfo.py").write_text(
        "def conninfo_to_dict(dsn):\n"
        "    from urllib.parse import parse_qs, urlsplit\n"
        "    url = urlsplit(dsn)\n"
        "    query = {key: val[0] for key, val in parse_qs(url.query).items()}\n"
        "    return dict(host=url.hostname, dbname=url.path.strip('/')) | query\n")
    return {"PYTHONPATH": str(tmp_path), "PATH": os.environ["PATH"]}


DRIVER = """
import os
from pathlib import Path

class Connection:
    def __enter__(self): return self
    def __exit__(self, *args): pass
    def execute(self, query):
        assert query == 'SELECT 1'
        return self
    def fetchone(self): return (1,)

def connect(dsn, **kwargs):
    assert dsn == os.environ['PG_DSN']
    assert 'PGHOSTADDR' not in os.environ
    Path(os.environ.get('REFERENCE_LOG', 'reference-request')).write_text('SELECT 1')
    return Connection()
"""


def test_only_changed_or_added_keeper_test_files_are_chosen(tmp_path):
    (tmp_path / "tests").mkdir()
    for name in ("test_keeper_a.py", "test_keeper_b.py", "test_other.py", "keeper_util.py"):
        (tmp_path / "tests" / name).write_text("")
    chosen = selector().keeper_postgres_files(
        tmp_path, ["tests/test_keeper_a.py", "tests/test_other.py", "tests/test_keeper_gone.py",
                   "tests/keeper_util.py", "src/plangraph/keeper/db.py"])
    assert chosen == ["tests/test_keeper_a.py"]


def test_postgres_tools_come_from_pg_bin_then_the_path(tmp_path):
    log = tmp_path / "log"
    directory = stub_bin(tmp_path, log)
    mod = selector()
    assert mod.postgres_bin({"PG_BIN": str(directory), "PATH": ""}) == directory
    assert mod.postgres_bin({"PATH": str(directory)}) == directory
    assert mod.postgres_bin({"PATH": str(tmp_path / "nothing"), "PG_BIN": ""}, search=()) is None


def test_a_host_without_postgres_says_so_and_does_not_fail(tmp_path, capsys):
    mod = selector()
    (tmp_path / "tests").mkdir()
    (tmp_path / "tests/test_keeper_a.py").write_text("")
    code = mod.run_keeper_postgres(tmp_path, ["tests/test_keeper_a.py"],
                                   {"PATH": "", "HOME": str(tmp_path)}, search=())
    assert code is None
    assert "keeper-postgres: SKIPPED: no Postgres binaries on this host" in capsys.readouterr().out


def test_optional_postgres_run_skips_without_psycopg(tmp_path, capsys):
    log = tmp_path / "log"
    directory = stub_bin(tmp_path, log)
    (tmp_path / "tests").mkdir()
    (tmp_path / "tests/test_keeper_a.py").write_text("")
    started = []

    def runner(command, **kwargs):
        started.append(command)
        return type("R", (), {"returncode": 3})()

    env = stub_driver(tmp_path, "raise ModuleNotFoundError('psycopg')\n")
    code = selector().run_keeper_postgres(tmp_path, ["tests/test_keeper_a.py"],
                                          dict(env, PG_BIN=str(directory)), runner=runner)
    assert code is None
    assert "keeper-postgres: SKIPPED: Python cannot import psycopg" in capsys.readouterr().out
    assert not started and not log.exists()


def test_the_files_run_with_the_postgres_backend_on_a_throwaway_cluster(tmp_path):
    log = tmp_path / "log"
    directory = stub_bin(tmp_path, log)
    mod = selector()
    (tmp_path / "tests").mkdir()
    (tmp_path / "tests/test_keeper_a.py").write_text("")
    seen = {}

    def runner(command, **kwargs):
        seen["command"], seen["env"] = command, kwargs["env"]
        return type("R", (), {"returncode": 3})()

    code = mod.run_keeper_postgres(tmp_path, ["tests/test_keeper_a.py"],
                                   dict(stub_driver(tmp_path, DRIVER), PG_BIN=str(directory)), runner=runner)
    assert code == 3                                            # a failing Postgres run fails the checks
    assert seen["command"][-1] == "tests/test_keeper_a.py"
    assert seen["env"]["PG_KEEPER_BACKEND"] == "postgres"
    assert seen["env"]["PG_DSN"].startswith("postgresql://postgres@/keeper?host=")
    calls = log.read_text()
    assert "initdb" in calls and "pg_ctl" in calls and "createdb" in calls
    assert calls.rstrip().splitlines()[-1].startswith("pg_ctl") and "stop" in calls.splitlines()[-1]


def test_an_existing_pg_dsn_is_used_without_starting_a_cluster(tmp_path):
    mod = selector()
    (tmp_path / "tests").mkdir()
    (tmp_path / "tests/test_keeper_a.py").write_text("")
    seen = {}

    def runner(command, **kwargs):
        seen["env"] = kwargs["env"]
        assert (tmp_path / "reference-request").read_text() == "SELECT 1"
        return type("R", (), {"returncode": 0})()

    dsn = "postgresql://tester@fixture.invalid/keeper"
    env = dict(stub_driver(tmp_path, DRIVER), PLANGRAPH_TEST_PG_DSN=dsn, PG_DSN="postgresql:///other")
    assert mod.run_keeper_postgres(tmp_path, ["tests/test_keeper_a.py"], env, runner=runner) == 0
    assert seen["env"]["PG_DSN"] == dsn


def test_nothing_changed_means_no_postgres_run(tmp_path, capsys):
    assert selector().run_keeper_postgres(tmp_path, ["src/x.py"], {}) == 0
    assert capsys.readouterr().out == ""


def test_inherited_dsn_never_admits_an_external_database(tmp_path, capsys):
    (tmp_path / "tests").mkdir()
    (tmp_path / "tests/test_keeper_a.py").touch()
    calls = []
    code = selector().run_keeper_postgres(
        tmp_path, ["tests/test_keeper_a.py"], {"PG_DSN": "postgresql:///keeper", "PATH": ""},
        runner=lambda *args, **kwargs: calls.append(args), search=())
    assert code is None
    assert not calls
    assert "keeper-postgres: SKIPPED: no Postgres binaries" in capsys.readouterr().out


def test_disposable_fixture_uses_a_private_socket_and_preflights_it(tmp_path, capsys):
    log = tmp_path / "calls"
    tools = stub_bin(tmp_path, log)
    env = stub_driver(tmp_path, DRIVER)
    env.update(PG_BIN=str(tools), PG_DSN="postgresql:///keeper", PGHOSTADDR="192.0.2.1")
    (tmp_path / "tests").mkdir()
    (tmp_path / "tests/test_keeper_a.py").touch()
    sockets = []

    def run(command, *, cwd, env):
        from urllib.parse import parse_qs, urlsplit
        socket_dir = Path(parse_qs(urlsplit(env["PG_DSN"]).query)["host"][0])
        sockets.append(socket_dir)
        assert stat.S_IMODE(socket_dir.stat().st_mode) == 0o700
        assert "listen_addresses=''" in log.read_text()
        assert f" -h {socket_dir} " in log.read_text()
        assert (cwd / "reference-request").read_text() == "SELECT 1"
        assert command[:3] == [sys.executable, "-m", "pytest"]
        return subprocess.CompletedProcess(command, 3)

    assert selector().run_keeper_postgres(
        tmp_path, ["tests/test_keeper_a.py"], env, runner=run) == 3
    assert len(sockets) == 1 and not sockets[0].exists()
    assert "KEEPER_POSTGRES head=workspace result=failed" in capsys.readouterr().out


def test_a_broken_selected_driver_skips_before_starting_postgres(tmp_path, capsys):
    log = tmp_path / "calls"
    env = stub_driver(tmp_path, "raise ImportError('libpq unavailable')\n")
    env["PG_BIN"] = str(stub_bin(tmp_path, log))
    (tmp_path / "tests").mkdir()
    (tmp_path / "tests/test_keeper_a.py").touch()
    assert selector().run_keeper_postgres(tmp_path, ["tests/test_keeper_a.py"], env) is None
    assert not log.exists()
    assert "keeper-postgres: SKIPPED: Python cannot import psycopg" in capsys.readouterr().out


def test_bad_reference_request_fails_and_cleans_up_before_pytest(tmp_path, capsys):
    log = tmp_path / "calls"
    env = stub_driver(tmp_path, DRIVER.replace("return (1,)", "return (2,)"))
    env["PG_BIN"] = str(stub_bin(tmp_path, log))
    (tmp_path / "tests").mkdir()
    (tmp_path / "tests/test_keeper_a.py").touch()
    assert selector().run_keeper_postgres(tmp_path, ["tests/test_keeper_a.py"], env,
                                          runner=lambda *args, **kwargs: None) == 1
    assert log.read_text().splitlines()[-1].endswith("stop")
    assert "keeper-postgres: FAIL: reference request failed" in capsys.readouterr().out


def test_an_authorized_dsn_cannot_fall_back_to_the_default_socket(tmp_path, capsys):
    (tmp_path / "tests").mkdir()
    (tmp_path / "tests/test_keeper_a.py").touch()
    env = dict(stub_driver(tmp_path, DRIVER), PLANGRAPH_TEST_PG_DSN="postgresql:///keeper")
    assert selector().run_keeper_postgres(tmp_path, ["tests/test_keeper_a.py"], env) == 1
    assert not (tmp_path / "reference-request").exists()
    assert "keeper-postgres: FAIL: test DSN requires explicit host and database" in capsys.readouterr().out


@pytest.mark.parametrize(("skip", "dirty"), [(True, False), (False, False), (False, True)])
def test_local_cli_reports_pg_coverage_and_checkout_identity(tmp_path, skip, dirty):
    root = tmp_path / "checkout"
    (root / "tests").mkdir(parents=True)
    (root / ".gitignore").write_text("__pycache__/\n.pytest_cache/\n")
    path = "tests/test_keeper_a.py"
    (root / path).write_text("""
import os
import pytest

def test_fixture():
    if os.environ.get('PG_KEEPER_BACKEND') == 'postgres':
        assert os.environ['PG_DSN'] == 'postgresql://tester@fixture.invalid/keeper'
        if os.environ['SKIP_FIXTURE_CASE'] == '1':
            pytest.skip('fixture-specific exclusion')
    else:
        assert 'PG_DSN' not in os.environ
        assert 'PLANGRAPH_TEST_PG_DSN' not in os.environ
""")
    env = {**os.environ, **stub_driver(tmp_path, DRIVER)}
    env.update(SKIP_FIXTURE_CASE=str(int(skip)), PLANGRAPH_TEST_PG_DSN="postgresql://tester@fixture.invalid/keeper",
               PG_DSN="postgresql:///other", PG_KEEPER_BACKEND="sqlite",
               REFERENCE_LOG=str(tmp_path / "reference-request"),
               GIT_AUTHOR_NAME="Fixture", GIT_AUTHOR_EMAIL="fixture@example.invalid",
               GIT_COMMITTER_NAME="Fixture", GIT_COMMITTER_EMAIL="fixture@example.invalid")

    def git(*args):
        return subprocess.check_output(["git", *args], cwd=root, env=env, text=True).strip()

    git("init", "-q")
    git("add", ".")
    git("commit", "-qm", "fixture")
    head = git("rev-parse", "HEAD")
    if dirty:
        (root / "untracked").touch()
    result = subprocess.run([sys.executable, str(Path(selector().__file__)), "--root", str(root),
                             "--base", head, "--changed", path, "--local", "--files-only", "--run", "-n", "0"],
                            cwd=root, env=env, capture_output=True, text=True, timeout=60)
    assert result.returncode == 0, result.stdout + result.stderr
    assert ("keeper-postgres: SKIPPED: no selected PostgreSQL tests executed" in result.stdout) == skip
    assert f"KEEPER_POSTGRES head={'workspace' if dirty else head} result={'skipped' if skip else 'passed'}" in result.stdout
    assert result.stdout.splitlines()[-1] == f"AFFECTED rc=0 batches={1 if skip else 2} failed=0"
