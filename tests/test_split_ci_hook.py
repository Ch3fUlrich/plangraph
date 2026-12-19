"""Exercise preflight delegation through the production hook entry point."""
from pathlib import Path
import runpy
import subprocess

import pytest
from test_hooks_prepush import HOOK, commit_file, commit_symlink, git


CHECKER = HOOK.parent.parent / "check_file_size.py"
POLICY_PATH = "tools/check_file_size.py"


@pytest.fixture
def size_gate(tmp_path, monkeypatch):
    monkeypatch.chdir(tmp_path)
    monkeypatch.delenv("FILESIZE_REQUIRE_BASE", raising=False)
    git(tmp_path, "init", "-qb", "main")
    hook = runpy.run_path(str(HOOK))
    scope = hook["file_size_gate"].__globals__
    # Model an installed checker with a lower checkout default.
    trusted = tmp_path.with_suffix(".trusted.py")
    trusted.write_text(CHECKER.read_text().replace("\nLIMIT = 1000\n", "\nLIMIT = 800\n"))
    monkeypatch.setitem(scope, "FILE_SIZE", trusted)
    return hook["file_size_gate"]


def test_trusted_file_size_gate_uses_each_pushed_tree(size_gate, tmp_path, capsys):
    commit_file(tmp_path, "source.py", "x\n" * 900)
    commit_file(tmp_path, "tools/hooks/pre-push", "raise RuntimeError('pushed hook ran')\n")
    main = commit_file(tmp_path, POLICY_PATH,
                       "LIMIT = 1000\nraise RuntimeError('pushed checker ran')\n")
    narrow = commit_file(tmp_path, POLICY_PATH, "LIMIT = 850\n")
    (tmp_path / POLICY_PATH).write_text("LIMIT = 700\n")

    assert size_gate(main) == 0
    assert size_gate(narrow) == 1
    assert "source.py: 900 lines > 850" in capsys.readouterr().err
    assert size_gate(main) == 0

    commit_file(tmp_path, POLICY_PATH, "LIMIT = 1000\n")
    over = commit_file(tmp_path, "source.py", "x\n" * 1001)
    assert size_gate(over) == 1
    assert "source.py: 1001 lines > 1000" in capsys.readouterr().err


@pytest.mark.parametrize("policy", ["LIMIT = 1001", "LIMIT = 1000000", "LIMIT = 0",
                                   "LIMIT = 1000 + 0", "LIMIT = True",
                                   "LIMIT = 1000\nLIMIT = 800", "LIMIT ="])
def test_trusted_file_size_gate_refuses_invalid_policy(size_gate, tmp_path, capsys, policy):
    head = commit_file(tmp_path, POLICY_PATH, policy + "\n")
    assert size_gate(head) == 1
    assert f"{POLICY_PATH}: invalid source limit" in capsys.readouterr().err


@pytest.mark.parametrize("policy", [
    "LIMIT = 1000\ndef local():\n    LIMIT = 1\n",
    "LIMIT = 1000\ndef local():\n    for LIMIT in range(1):\n        pass\n",
])
def test_trusted_file_size_gate_ignores_nested_limit_bindings(size_gate, tmp_path, policy):
    # Only a module-level assignment declares the source cap; a function-local
    # reuse of the name must not turn a valid policy into an invalid one.
    head = commit_file(tmp_path, POLICY_PATH, policy)
    assert size_gate(head) == 0


def test_trusted_file_size_gate_refuses_nonregular_policy(size_gate, tmp_path, capsys):
    commit_file(tmp_path, POLICY_PATH, "LIMIT = 1000\n")
    head = commit_symlink(tmp_path, POLICY_PATH, "LIMIT = 1000")
    assert size_gate(head) == 1
    assert f"{POLICY_PATH}: expected a regular file" in capsys.readouterr().err


def test_trusted_file_size_gate_keeps_old_limit_without_policy(size_gate, tmp_path, capsys):
    head = commit_file(tmp_path, "source.py", "x\n" * 801)
    assert size_gate(head) == 1
    assert "source.py: 801 lines > 800" in capsys.readouterr().err


def test_trusted_file_size_gate_keeps_docs_at_the_default_limit(size_gate, tmp_path, capsys):
    # The base raised docs to the same 1,000-line default as source; only the
    # explicit docs/SPAWNER.md cap is tighter.
    commit_file(tmp_path, POLICY_PATH, "LIMIT = 1000\n")
    commit_file(tmp_path, "source.py", "x\n" * 900)
    commit_file(tmp_path, "docs/SPAWNER.md", "x\n" * 728)
    head = commit_file(tmp_path, "README.md", "x\n" * 900)
    assert size_gate(head) == 0
    assert capsys.readouterr().err == ""
    head = commit_file(tmp_path, "docs/SPAWNER.md", "x\n" * 729)
    assert size_gate(head) == 1
    err = capsys.readouterr().err
    assert "README.md:" not in err
    assert "docs/SPAWNER.md: 729 lines > doc cap 728" in err


def test_trusted_file_size_gate_uses_original_git_objects(size_gate, tmp_path, capsys):
    commit_file(tmp_path, POLICY_PATH, "LIMIT = 1000\n")
    original = commit_file(tmp_path, "source.py", "x\n" * 1001)
    smaller = commit_file(tmp_path, "source.py", "x\n" * 900)
    git(tmp_path, "replace", original, smaller)
    assert size_gate(original) == 1
    assert "source.py: 1001 lines > 1000" in capsys.readouterr().err
