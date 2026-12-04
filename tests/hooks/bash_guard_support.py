"""Shared helpers for the bash-guard hook tests (tests/hooks/test_bash_guard_*.py).

Not collected by pytest (no ``test_`` prefix). The rules are imported in
process through the ``guard`` fixture, which has ``tools/hooks`` on
``sys.path`` only while importing - a test module never leaves it there. The
hook contract itself (stdin JSON, exit code, stderr) is driven through a real
subprocess with ``run_hook``: a hook that behaves when called but not when run
is not proven.
"""
import json
import os
import subprocess
import sys
import types
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[2]
HOOKS = ROOT / "tools" / "hooks"
HOOK = HOOKS / "bash_guard.py"
MIB = 1024 * 1024


@pytest.fixture(scope="module")
def guard():
    """The hook, rules and scanner modules; ``check`` is ``check_command``."""
    sys.path.insert(0, str(HOOKS))
    try:
        import bash_guard
        import bash_guard_rules
        import bash_guard_rules2
    finally:
        sys.path.remove(str(HOOKS))
    return types.SimpleNamespace(hook=bash_guard, rules=bash_guard_rules,
                                 scanner=bash_guard_rules2,
                                 check=bash_guard_rules.check_command)


def cases(table, argnames="name,cmd,needle"):
    """Parametrize a test over table rows, using each row's first item as test id."""
    return pytest.mark.parametrize(argnames, table, ids=[row[0] for row in table])


def payload(command, tool="Bash"):
    return json.dumps({"tool_name": tool, "tool_input": {"command": command}})


def run_hook(stdin, *, cwd=None):
    """Run tools/hooks/bash_guard.py with `stdin` (str or bytes); returns the CompletedProcess."""
    data = stdin if isinstance(stdin, bytes) else stdin.encode("utf-8")
    return subprocess.run([sys.executable, "-I", str(HOOK)], input=data,
                          capture_output=True, timeout=60, cwd=cwd)


def run_bash(command, *, cwd=None):
    return run_hook(payload(command), cwd=cwd)


def _git(path, *args):
    subprocess.run(["git", "-C", str(path), "-c", "user.name=t", "-c", "user.email=t@example.invalid", *args],
                   check=True, capture_output=True)


@pytest.fixture
def cargo_env(tmp_path, monkeypatch):
    """A main checkout, a plain project, a shared target and a hook env without a target variable."""
    for name in ("CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR", "CARGO_HOME", "XDG_CACHE_HOME",
                 "PLANGRAPH_CARGO_TARGET_DIR"):
        monkeypatch.delenv(name, raising=False)
    if "RUSTUP_HOME" not in os.environ:
        monkeypatch.setenv("RUSTUP_HOME", str(Path.home() / ".rustup"))
    monkeypatch.setenv("HOME", str(tmp_path / "home"))
    monkeypatch.setenv("PWD", str(tmp_path))
    main = tmp_path / "code" / "proj"
    (main / "rust").mkdir(parents=True)
    (main / "rust" / "Cargo.toml").write_text("[workspace]\n")
    (main / "Cargo.toml").write_text("[workspace]\n")
    _git(main, "init", "-q")
    _git(main, "add", "-A")
    _git(main, "commit", "-qm", "init")
    plain = tmp_path / "plain"
    plain.mkdir()
    (plain / "Cargo.toml").write_text("[package]\nname = 'p'\nversion = '0.1.0'\n[lib]\npath = 'lib.rs'\n")
    (plain / "lib.rs").touch()
    shared = tmp_path / "home" / ".cache" / "plangraph" / "cargo-target"
    shared.mkdir(parents=True)
    return types.SimpleNamespace(main=main, rust=main / "rust", plain=plain, shared=shared, tmp=tmp_path)
