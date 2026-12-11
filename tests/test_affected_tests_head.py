"""Committed comparisons must not include checkout-only paths."""
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys

import pytest

from test_affected_tests import _asset_repo, selector


@pytest.mark.parametrize('survivor', ['dead', 'covered', 'new', 'uncovered', 'mixed'])
def test_local_python_deletion_selects_only_live_consumers(tmp_path, monkeypatch, capsys, survivor):
    """Run the fast-check selector on an actual Git deletion, including any surviving importers."""
    files = {
        'src/fixture/dead.py': 'VALUE = 1\n',
        'tests/test_removed.py': 'from fixture.dead import VALUE\n',
        'tests/test_check_file_size.py': 'def test_policy(): pass\n',
    }
    if survivor in {'covered', 'new', 'mixed'}:
        files['src/fixture/reachable.py'] = 'from fixture.dead import VALUE\n'
        files['tests/test_reachable.py'] = 'from fixture import reachable\n'
    if survivor in {'uncovered', 'mixed'}:
        files['src/fixture/uncovered.py'] = 'from fixture.dead import VALUE\n'
    git = _asset_repo(tmp_path, {p: text for p, text in files.items()
                                if survivor != 'new' or 'reachable' not in p})
    base = git('rev-parse', 'HEAD').strip()
    (tmp_path / 'src/fixture/dead.py').unlink()
    (tmp_path / 'tests/test_removed.py').unlink()
    git('commit', '-qam', 'remove leaf code and tests')
    if survivor == 'new':
        for path in ('src/fixture/reachable.py', 'tests/test_reachable.py'):
            (tmp_path / path).write_text(files[path])
    args = ['affected_tests.py', '--base', base, '--local', '--files-only']
    if survivor == 'new':
        args += ['--changed', 'src/fixture/dead.py']
    elif survivor == 'dead':
        args += ['--run', '--require-tests', '-n', '0']
    monkeypatch.setattr(sys, 'argv', args)
    code = selector().main(root=tmp_path)
    result = capsys.readouterr()
    plan = json.loads(result.out.splitlines()[0])
    if survivor in {'uncovered', 'mixed'}:
        assert code == 1
        assert 'unresolved importers' in plan['reason']
        assert 'src/fixture/uncovered.py' in result.err
    else:
        expected = ['tests/test_check_file_size.py']
        if survivor in {'covered', 'new'}:
            expected.append('tests/test_reachable.py')
        assert plan['tests'] == expected
        assert code == 0
        if survivor == 'dead':
            assert 'AFFECTED rc=0 batches=1 failed=0' in result.out


def test_rust_source_changes_always_select_dependency_guard(tmp_path):
    script = Path(__file__).resolve().parents[1] / 'tools/affected_tests.py'
    spec = importlib.util.spec_from_file_location('affected_tests', script)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    guard = tmp_path / 'tests/test_spawner_import_guard.py'
    guard.parent.mkdir()
    guard.write_text('def test_guard(): pass')
    for options in ({}, {'local': True}, {'files_only': True}):
        plan = module.select_tests(tmp_path, ['rust/crate/tests/new.rs'], **options)
        assert plan['tests'] == ['tests/test_spawner_import_guard.py']


def test_head_excludes_untracked_staged_and_worktree_changes(tmp_path, monkeypatch):
    script = Path(__file__).resolve().parents[1] / "tools/affected_tests.py"
    env = dict((key, value) for key, value in os.environ.items() if not key.startswith("GIT_"))
    env.update(GIT_CONFIG_GLOBAL="/dev/null", GIT_CONFIG_NOSYSTEM="1",
               GIT_CONFIG_COUNT="2", GIT_CONFIG_KEY_0="core.hooksPath",
               GIT_CONFIG_VALUE_0="/dev/null", GIT_CONFIG_KEY_1="init.templateDir",
               GIT_CONFIG_VALUE_1="", GIT_AUTHOR_NAME="Test", GIT_COMMITTER_NAME="Test",
               GIT_AUTHOR_EMAIL="test@example.invalid",
               GIT_COMMITTER_EMAIL="test@example.invalid")
    for key in list(os.environ):
        if key.startswith("GIT_"):
            monkeypatch.delenv(key)
    for key, value in env.items():
        if key.startswith("GIT_"):
            monkeypatch.setenv(key, value)

    def git(*args):
        return subprocess.check_output(["git", *args], cwd=tmp_path, env=env, text=True).strip()

    git("init", "-q")
    tests = tmp_path / "tests"
    tests.mkdir()
    for name in ("committed", "staged", "worktree"):
        (tests / f"test_{name}.py").write_text("VALUE = 1\n")
    git("add", ".")
    git("commit", "-qm", "base")
    base = git("rev-parse", "HEAD")
    (tests / "test_committed.py").write_text("VALUE = 2\n")
    git("commit", "-qam", "committed change")
    head = git("rev-parse", "HEAD")
    (tests / "test_staged.py").write_text("VALUE = 3\n")
    git("add", ".")
    (tests / "test_worktree.py").write_text("VALUE = 4\n")
    (tests / "test_untracked.py").write_text("VALUE = 5\n")

    def plan(*args):
        output = subprocess.check_output(
            [sys.executable, str(script), "--root", str(tmp_path), "--base", base, *args],
            env=env, text=True)
        return json.loads(output)["tests"]

    assert plan("--head", head) == ["tests/test_committed.py"]
    assert plan("--head", base) == []
    spec = importlib.util.spec_from_file_location("affected_tests", script)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    expected = ["tests/test_committed.py", "tests/test_staged.py",
                "tests/test_untracked.py", "tests/test_worktree.py"]
    assert module.changed_files(tmp_path, base) == expected
    assert module.changed_files(tmp_path, base, "") == expected
