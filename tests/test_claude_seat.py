"""Hermetic argv contracts for the lean Claude review harness."""

import json
import socket
import subprocess
import sys
from pathlib import Path

import pytest

from plangraph.routing_support import claude_seat
from plangraph.routing_support.claude_seat import (
    REVIEW_DENIED,
    REVIEW_TOOLS,
    claude_access_args,
)
from plangraph.routing_support.clients import build_command


@pytest.mark.parametrize("role", ["review", "implement", "orchestrate"])
@pytest.mark.parametrize("mode", ["tools", "inline-only", "prompt-only"])
def test_role_mode_argv(role, mode, tmp_path, monkeypatch):
    monkeypatch.chdir(tmp_path)
    cmd = build_command("p", "claude/test", role=role, client="claude",
                        tool_mode=mode)
    prefix = ["claude", "-p", "--model", "claude/test", "--output-format", "stream-json", "--verbose"]
    args = claude_access_args(role, mode)
    assert cmd == prefix + args
    if role == "orchestrate":
        assert args == ["--permission-mode", "plan"]  # V5: exact old argv for roles that never write
        return
    if role == "implement":
        assert args[:2] == ["--permission-mode", "acceptEdits"]  # LE-CLAUDE-IMPLEMENT-RUNS-CAN-EDIT
        return
    # V1: permission strings remain exactly the old layer, never broadened.
    assert args[:8] == ["--permission-mode", "default", "--setting-sources", "user",
                        "--allowedTools", REVIEW_TOOLS, "--disallowedTools", REVIEW_DENIED]
    assert args[args.index("--tools") + 1] == ("" if mode == "prompt-only" else "Read,Grep,Glob,Bash")
    assert "--strict-mcp-config" in args
    assert "--disable-slash-commands" in args
    config = Path(args[args.index("--mcp-config") + 1])
    assert config.is_absolute() and config.is_file()
    assert json.loads(config.read_text()) == {"mcpServers": {}}


@pytest.mark.parametrize("role", ["implement", "fix"])
def test_writer_can_edit_and_commit_but_never_push(role):
    args = claude_access_args(role)
    assert args[args.index("--permission-mode") + 1] == "acceptEdits"
    allowed = args[args.index("--allowedTools") + 1].split(",")
    assert {"Read", "Edit", "Write", "Bash(git add *)", "Bash(git commit *)"} <= set(allowed)
    denied = args[args.index("--disallowedTools") + 1].split(",")
    assert {"Bash(git push*)", "Bash(git config*)", "Bash(*--no-verify*)"} <= set(denied)
    assert "bypassPermissions" not in args and "--dangerously-skip-permissions" not in args
    assert "--strict-mcp-config" in args   # a writer gets no spawner or other MCP server
    config = Path(args[args.index("--mcp-config") + 1])
    assert json.loads(config.read_text()) == {"mcpServers": {}}


def test_writer_identity_is_the_git_author_and_committer_only():
    env = {"GIT_AUTHOR_NAME": "w", "GIT_AUTHOR_EMAIL": "run-x@writer.plangraph.invalid",
           "GIT_COMMITTER_NAME": "w", "GIT_COMMITTER_EMAIL": "run-x@writer.plangraph.invalid",
           "GIT_DIR": "/elsewhere", "ANTHROPIC_API_KEY": "v"}
    assert claude_seat.writer_identity(env) == {k: v for k, v in env.items() if k.startswith(("GIT_AUTHOR", "GIT_COMMITTER"))}
    assert claude_seat.writer_identity(None) == {}


@pytest.mark.parametrize("client", [None, "claude"])
@pytest.mark.parametrize("known", [True, False])
def test_clients_derives_leg_mode(monkeypatch, client, known):
    from dataclasses import replace

    from plangraph.planner import legs

    leg = replace(legs.DEFAULT_LEGS[-1], model="claude/test", tool_mode="prompt-only")
    monkeypatch.setattr(legs, "DEFAULT_LEGS", (leg,) if known else ())
    cmd = build_command("p", "claude/test", role="review", client=client,
                        gateway=False)
    assert cmd[cmd.index("--tools") + 1] == ("" if known else "Read,Grep,Glob,Bash")


def test_clients_explicit_mode_overrides_leg(monkeypatch):
    from dataclasses import replace

    from plangraph.planner import legs

    monkeypatch.setattr(legs, "DEFAULT_LEGS", (
        replace(legs.DEFAULT_LEGS[-1], tool_mode="inline-only"),))
    cmd = build_command("p", "claude-haiku-5-5", role="review", client="claude",
                        tool_mode="tools")
    assert cmd[cmd.index("--tools") + 1] == "Read,Grep,Glob,Bash"


def test_gateway_prompt_only(monkeypatch, tmp_path):
    import tempfile

    monkeypatch.setattr(tempfile, "tempdir", str(tmp_path))
    monkeypatch.setenv("OPENCODE_CONFIG_CONTENT", '{"providers":{"fixture":{}}}')
    cmd = build_command("/not-a-command", "test/unregistered", role="review",
                        client="opencode", tool_mode="prompt-only")
    assert cmd[0] == sys.executable
    config = json.loads(Path(cmd[2]).read_text())
    assert cmd[3:] == ["opencode", "run", "--standalone", "--model",
                       "test/unregistered", "--agent", "lean-review"]
    agent = config["agents"]["lean-review"]
    assert agent["steps"] == 1  # OpenCode final step removes tools entirely.
    assert agent["permissions"] == [{"action": "*", "resource": "*", "effect": "deny"}]
    assert {p["action"] for p in config["policies"]} == {
        "tool.use", "mcp.use", "skill.use", "plugin.use"}
    assert all(p["effect"] == "deny" and p["resource"] == "*" for p in config["policies"])
    assert config["providers"] == {"fixture": {}}
    assert "/not-a-command" not in cmd  # prompt goes over stdin, not slash dispatch


def test_package_resource():
    import tomllib
    from importlib.resources import files

    assert json.loads(files("plangraph").joinpath("config/empty-mcp.json").read_text()) == {"mcpServers": {}}
    packaging = tomllib.loads(Path("pyproject.toml").read_text())
    assert "config/*.json" in packaging["tool"]["setuptools"]["package-data"]["plangraph"]


@pytest.mark.parametrize("shape", ["direct", "binary_symlink", "directory_alias",
                                   "relative", "external_bin", "config_symlink", "config_home"])
def test_sonnet_refuses_checkout_interpreter_before_use(tmp_path, monkeypatch, shape):
    """A reviewed checkout cannot supply the interpreter or the venv startup config."""
    from plangraph.planner.legs import EXPLICIT_LEGS, REVIEW_SONNET

    checkout = tmp_path / "review"
    outside = tmp_path / "trusted"
    checkout.mkdir()
    outside.mkdir()
    local_bin = checkout / "venv/bin"
    local_bin.mkdir(parents=True)
    (local_bin / "python3").touch()
    external_bin = outside / "bin"
    external_bin.mkdir()
    (external_bin / "python3").touch()
    (external_bin / "pytest").touch()
    prefix = outside
    if shape == "direct":
        prefix = local_bin.parent
        (local_bin / "pytest").touch()
    elif shape == "binary_symlink":
        (external_bin / "python3").unlink()
        (external_bin / "python3").symlink_to(local_bin / "python3")
    elif shape == "directory_alias":
        prefix = outside / "alias"
        prefix.symlink_to(local_bin.parent, target_is_directory=True)
        (local_bin / "pytest").touch()
    elif shape == "relative":
        monkeypatch.chdir(checkout)
        prefix = Path("venv")
        (local_bin / "pytest").touch()
    elif shape == "external_bin":
        prefix = outside / "alias"
        local_bin.joinpath("python3").unlink()
        local_bin.rmdir()
        local_bin.symlink_to(external_bin, target_is_directory=True)
        (local_bin.parent / "pyvenv.cfg").write_text("home = fixture\n")
        prefix.symlink_to(local_bin.parent, target_is_directory=True)
    elif shape == "config_symlink":
        (checkout / "pyvenv.cfg").touch()
        (outside / "pyvenv.cfg").symlink_to(checkout / "pyvenv.cfg")
    elif shape == "config_home":
        (outside / "pyvenv.cfg").write_text(f"home = {local_bin}\n")

    monkeypatch.setattr(sys, "prefix", str(prefix))
    monkeypatch.setattr(claude_seat, "sandbox_available", lambda _: pytest.fail("probed the interpreter"))
    leg = next(leg for leg in EXPLICIT_LEGS if leg.id == REVIEW_SONNET)
    argv = claude_access_args("review")
    captures = {}
    event = claude_seat.configure_review_tests(argv, {}, leg, "review", captures, "fixture",
                                               worktree=checkout)
    assert event["event"] == "checkout_interpreter_refused"
    assert argv[argv.index("--tools") + 1] == "Read,Grep,Glob"
    assert captures == {}


def test_sonnet_keeps_worker_cargo_target(tmp_path, monkeypatch):
    from plangraph.planner.legs import EXPLICIT_LEGS, REVIEW_SONNET
    from plangraph.routing_support import claude_seat

    monkeypatch.setattr(claude_seat, "sandbox_available", lambda _: True, raising=False)
    leg = next(leg for leg in EXPLICIT_LEGS if leg.id == REVIEW_SONNET)
    argv = claude_access_args("review")
    target = tmp_path / "target"
    startup = {"PYTHONHOME": "fixture", "PYTHONPATH": "fixture", "PYTHONSTARTUP": "fixture"}
    env, run_dirs = {"CARGO_TARGET_DIR": str(target), **startup}, {}
    claude_seat.configure_review_tests(argv, env, leg, "review", run_dirs, "fixture",
                           review_target=str(target))

    sandbox = json.loads(argv[argv.index("--settings") + 1])["sandbox"]
    assert not startup.keys() & env.keys()
    assert Path(env["CARGO_TARGET_DIR"]) == target
    assert Path(env["CARGO_BUILD_BUILD_DIR"]) == target
    assert Path(env["TMPDIR"]) == run_dirs["fixture"]
    assert run_dirs["fixture"].parent == target.parent
    assert set(sandbox["filesystem"]["allowWrite"]) == {str(target), env["TMPDIR"]}


def test_unknown_model_tools(monkeypatch):
    from plangraph.routing_support import clients

    def reject(_):
        raise ValueError("unregistered")
    monkeypatch.setattr(clients, "detect_client_for_model", reject)
    assert build_command("p", "legacy-alias", role="review") == [
        "opencode", "run", "--standalone", "--model", "legacy-alias"]


def test_default_review_modes():
    from plangraph.planner.legs import DEFAULT_LEGS

    assert any(leg.tool_mode == "inline-only" for leg in DEFAULT_LEGS)
    leg = next(leg for leg in DEFAULT_LEGS if leg.harness == "claude")
    cmd = build_command("p", leg.model, client="claude", role="review")
    assert cmd[cmd.index("--tools") + 1] == ""


def test_sonnet_without_sandbox_is_read_only(tmp_path, monkeypatch):
    from plangraph.planner.legs import EXPLICIT_LEGS, REVIEW_SONNET
    from plangraph.routing_support import claude_seat

    monkeypatch.setattr(claude_seat, "sandbox_available", lambda _: False, raising=False)
    monkeypatch.setattr(socket, "gethostname", lambda: "fixture-host")
    leg = next(leg for leg in EXPLICIT_LEGS if leg.id == REVIEW_SONNET)
    argv = claude_access_args("review")
    env, run_dirs = {}, {}
    event = claude_seat.configure_review_tests(argv, env, leg, "review", run_dirs, "fixture",
                                               review_target=tmp_path / "target")
    for flag in ("--allowedTools", "--tools"):
        assert argv[argv.index(flag) + 1] == "Read,Grep,Glob"
    assert argv[argv.index("--disallowedTools") + 1] == "Write,Edit,Bash,mcp__*"
    assert argv[argv.index("--setting-sources") + 1] == ""
    assert "--settings" not in argv
    assert "--restricted" in argv
    assert "TESTS: none: sandbox unavailable on fixture-host" in argv[-1]
    assert event == {"event": "sandbox_unavailable", "host": "fixture-host", "python_job_id": "fixture"}
    assert env == run_dirs == {}
    assert not (tmp_path / "target").exists()


@pytest.mark.parametrize("exit_code", [0, 1, None], ids=["pass", "fail", "timeout"])
def test_sandbox_smoke_result_is_cached(tmp_path, monkeypatch, exit_code):
    from plangraph.routing_support import claude_seat

    monkeypatch.setattr(claude_seat.sys, "platform", "linux")
    monkeypatch.setenv("XDG_CACHE_HOME", str(tmp_path / "cache"))
    env = {"PATH": str(tmp_path)}
    for name in ("bwrap", "socat"):
        binary = tmp_path / name
        binary.touch()
        binary.chmod(0o700)
    calls = []

    def smoke(argv, **kwargs):
        calls.append(argv)
        assert kwargs["timeout"] > 0
        assert kwargs["cwd"] == "/"
        if exit_code is None:
            raise subprocess.TimeoutExpired(argv, kwargs["timeout"])
        return subprocess.CompletedProcess(argv, exit_code)

    monkeypatch.setattr(subprocess, "run", smoke)
    assert claude_seat.sandbox_available(env) is (exit_code == 0)
    assert claude_seat.sandbox_available(env) is (exit_code == 0)
    assert len(calls) == 1
    assert calls[0][0] == str(tmp_path / "bwrap")

    (tmp_path / "socat").unlink()
    assert claude_seat.sandbox_available(env) is False
    assert len(calls) == 1


@pytest.mark.parametrize("command, allowed", [
    ("pytest -q tests/test_claude_seat.py", True),
    ("python3 -m pytest -q tests/test_claude_seat.py::test_package_resource", True),
    ("pytest -q tests/../tests/test_claude_seat.py", False),
    ("pytest -q tests\\test_claude_seat.py", False),
    ("pytest -q /opt/outside/test_x.py", False),
])
def test_review_pytest_paths_are_judged_by_text_not_platform_path_text(
        command, allowed, tmp_path, monkeypatch):
    # Windows renders Path text with backslashes; the policy regex is slash-only (CI Windows job).
    (tmp_path / "tests").mkdir()
    (tmp_path / "tests/test_claude_seat.py").write_text("")

    class BackslashPath(type(tmp_path)):
        def __str__(self):
            return super().__str__().replace("/", "\\")

    monkeypatch.setattr(claude_seat, "Path", BackslashPath)
    assert claude_seat._review_command(command, tmp_path) is allowed
