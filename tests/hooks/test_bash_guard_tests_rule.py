"""Host opt-in test placement policy and the cargo target rule."""
import json
import os
import shlex
import subprocess
import sys

from pathlib import Path

import pytest

from bash_guard_support import HOOK, cargo_env, guard  # noqa: F401


def test_placement_documentation_intake():
    root = Path(__file__).resolve().parents[2]
    assert "# Opt-in bash_guard test placement" not in (root / "CHANGELOG.md").read_text()
    doc = (root / "docs/TESTING.md").read_text()
    assert "\n### " not in doc.split("## Opt-in bash_guard test placement\n", 1)[1]
    for text in ("bash_guard", "pgtest-required", "agent-tests.slice", "kill-on-close"):
        assert text in doc


def test_guard_rules_size_limit():
    root = Path(__file__).resolve().parents[2]
    assert len((root / "tools/hooks/bash_guard_rules.py").read_text().splitlines()) <= 400

BARE = ["pytest", "py.test -q", "python -m pytest", "python3 -m pytest",
        "python3.12 -m pytest", "cargo test", "cargo nextest run",
        "X=1 pytest", "env X=1 pytest", "nice -n 10 pytest",
        "timeout 30 pytest", "env X=1 nice -n 10 timeout 30 cargo test",
        "bash -c 'pytest -q'", "eval 'cargo test'",
        "systemd-run --user --scope pytest",
        "python -W ignore -m pytest", "python -X dev -m pytest",
        "cargo +nightly test", "cargo +nightly nextest run",
        'systemd-run --user --scope --description "test run" pytest',
        "env -u UNUSED timeout --signal TERM 30 python -X dev -m pytest",
        "bash -c 'cargo +nightly test'", "eval 'python -W ignore -m pytest'",
        "systemd-run --slice=other pytest",
        "systemd-run --user pytest",
        "systemd-run --background cargo test",
        "systemd-run --expand-environment pytest",
        "X=1 env systemd-run --background cargo test",
        "bash -c 'systemd-run --expand-environment pytest'",
         "eval 'systemd-run --background cargo test'",
         "sudo pytest", "time pytest", "xargs -I{} pytest", "stdbuf -o0 pytest",
         "ionice pytest", "exec pytest", "sudo -u nobody pytest",
         "time -f pytest pytest", "xargs -I pytest pytest", "stdbuf -o 0 pytest",
         "ionice -c 3 pytest", "exec -a pytest pytest"]
ALLOWED = ["cargo build", "cargo clippy", "pytest --version",
           "pytest --collect-only", "grep pytest x", "echo cargo test",
           "nice -n 10 grep pytest x", "pgtest pytest", "pgtest cargo test",
           "systemd-run --slice agent-tests.slice pytest",
           "nice -n 10 systemd-run --user --scope -q --slice=agent-tests.slice "
           "-p MemoryMax=1G python3 -m pytest",
           "systemd-run --description pytest true",
           'systemd-run --description "cargo test" true',
           "env --unset pytest true", "cargo +nightly build",
           "python -W ignore -m pytest --collect-only",
           "python -X dev script.py pytest", "python -c pytest",
           "systemd-run --description pytest --slice agent-tests.slice pytest"]


@pytest.mark.parametrize("command", BARE + ALLOWED)
def test_no_marker(guard, monkeypatch, tmp_path, command):
    monkeypatch.setenv("XDG_CONFIG_HOME", str(tmp_path))
    assert guard.check(command) is None


@pytest.mark.parametrize("command", BARE + ALLOWED)
def test_marker(guard, monkeypatch, tmp_path, command):
    monkeypatch.setenv("XDG_CONFIG_HOME", str(tmp_path))
    marker = tmp_path / "plangraph" / "pgtest-required"
    marker.parent.mkdir()
    marker.touch()
    reason = guard.check(command)
    if command in BARE:
        assert reason and "use pgtest <command>" in reason
    else:
        assert reason is None


def test_unreadable_marker(guard, monkeypatch, tmp_path):
    monkeypatch.setenv("XDG_CONFIG_HOME", str(tmp_path))
    marker = tmp_path / "plangraph" / "pgtest-required"
    marker.mkdir(parents=True)  # Cannot be opened as a marker file, even as root.
    assert guard.check("pytest") is None


def test_placement_wrappers_are_local(guard, monkeypatch):
    import bash_guard_rules as rules
    from bash_guard_tests_rule import _PLACEMENT_WRAPPERS

    assert _PLACEMENT_WRAPPERS == {"sudo", "time", "xargs", "stdbuf", "ionice", "exec"}
    monkeypatch.setattr(rules, "_WRAPPERS", rules._WRAPPERS - _PLACEMENT_WRAPPERS)
    monkeypatch.setattr(rules, "tests_required", lambda: True)
    for command in BARE[-12:]:
        assert "use pgtest" in guard.check(command)


def test_marker_read_once(guard, monkeypatch):
    import bash_guard_rules as rules

    reads = []
    monkeypatch.setattr(rules, "tests_required", lambda: reads.append(1) or False)
    assert guard.check("echo ok; bash -c 'echo nested'; eval 'echo again'") is None
    assert reads == [1]


def test_default_marker(guard, monkeypatch, tmp_path):
    monkeypatch.delenv("XDG_CONFIG_HOME", raising=False)
    monkeypatch.setenv("HOME", str(tmp_path))
    marker = tmp_path / ".config/plangraph/pgtest-required"
    marker.parent.mkdir(parents=True)
    marker.touch()
    assert "use pgtest" in guard.check("pytest")


def test_unresolvable_home(guard, monkeypatch):
    from bash_guard_tests_rule import tests_required

    monkeypatch.delenv("HOME", raising=False)
    monkeypatch.delenv("XDG_CONFIG_HOME", raising=False)

    def missing_home():
        raise RuntimeError("Could not determine home directory.")

    monkeypatch.setattr(Path, "home", missing_home)
    assert tests_required() is False
    assert guard.check("pytest") is None


@pytest.mark.parametrize(("branch", "command", "grant", "denied"), [
    ("land/train-fixture", "pytest -q -n 3 tests", "", True),
    ("lane/fastgates-fixture", "python3 -m pytest -q ./tests/", "", True),
    ("lane/fastgates-fixture", "pytest -k example", "", True),
    ("lane/fastgates-fixture", "bash -c 'pytest -q .'", "", True),
    ("lane/fastgates-fixture", "pgtest pytest -q tests", "", True),
    ("lane/fastgates-fixture", "pytest -q tests/test_sample.py tests", "", True),
    ("lane/fastgates-fixture", "pytest -q tests/test_sample.py::test_sample", "", False),
    ("lane/fastgates-fixture", "pytest --collect-only tests", "", False),
    ("lane/fastgates-fixture", "python3 tools/affected_tests.py --run", "", False),
    ("lane/fastgates-fixture", "pytest -q tests", "D-123", False),
    ("lane/fastgates-fixture", "pytest -q tests", "approved", True),
    ("main", "pytest -q -n 3 tests", "", False),
])
def test_train_worktree_guards_full_pytest(tmp_path, monkeypatch, branch, command, grant, denied):
    subprocess.run(["git", "init", "-q", "-b", branch, str(tmp_path)], check=True)
    (tmp_path / "tests").mkdir()
    (tmp_path / "tests/test_sample.py").touch()
    monkeypatch.setenv("XDG_CONFIG_HOME", str(tmp_path))
    monkeypatch.setenv("PLANGRAPH_FULL_PYTEST_D_ID", grant)
    result = subprocess.run(
        [sys.executable, "-I", str(HOOK)],
        input=json.dumps({"cwd": str(tmp_path), "tool_name": "Bash", "tool_input": {"command": command}}),
        text=True, capture_output=True, timeout=10,
    )
    assert result.returncode == (2 if denied else 0), result.stderr
    if denied:
        assert "use python3 tools/affected_tests.py" in result.stderr


def _cargo(guard, env, template, cwd):
    return guard.check(template.format(**vars(env)), cwd=cwd)


DENY_FROM_MAIN = [
    "cargo build", "cargo test -p x", "cargo +nightly -q clippy --all-targets", "cargo --locked check",
    "pgtest cargo test", "pgtest cargo build", "python3 tools/pgtest.py cargo build", "tools/pgtest.py cargo test",
    "nice -n 5 pgtest cargo build", "pgtest env FOO=1 cargo build", "bash -c 'pgtest cargo test'",
    "env FOO=1 cargo build", "env -S 'cargo build'", 'env -S "CARGO_TARGET_DIR=target cargo test"',
    "env --split-string='cargo check'", "env -S'cargo build'", "CARGO_TARGET_DIR=target cargo build",
    "cargo build --target-dir target", "cargo test --target-dir={rust}/target", "cargo build --target-dir=./t",
    "cargo build -p x -- --target-dir /elsewhere",
    "export CARGO_TARGET_DIR=target; cargo build", "CARGO_BUILD_TARGET_DIR=target cargo build",
]
DENY_FROM_OUTSIDE = [
    "cd {main} && cargo build", "cd {rust}; cargo test -p x", "cd {main}/rust && pgtest cargo test",
    "cd /tmp && CARGO_TARGET_DIR={main}/rust/target cargo build",
    "cd /tmp && pgtest env CARGO_TARGET_DIR={main}/rust/target cargo build",
    "CARGO_TARGET_DIR={main}/rust/target cargo test", "cargo build --target-dir {main}/rust/target",
    "env CARGO_TARGET_DIR={main}/t cargo build", "env -S 'CARGO_TARGET_DIR={main}/t cargo build'",
    "export CARGO_TARGET_DIR={main}/t; cargo build", "export CARGO_TARGET_DIR={main}/t && pgtest cargo test",
    "cargo -C {rust} build", "cargo -Z unstable-options -C {rust} test",
    "cargo build --manifest-path {rust}/Cargo.toml", "cargo test --manifest-path={rust}/Cargo.toml",
    "pgtest cargo test --manifest-path {rust}/Cargo.toml", "env -C {rust} cargo build", "env -C {main} -S 'cargo build'",
    "bash -c 'cd {main} && cargo build'", "cd {main}; bash -c 'cargo test'", "eval 'cd {main}; cargo build'",
    # the target comes from the shell's own working directory, not the hook environment (PWD is the tmp dir)
    "cd {main} && CARGO_TARGET_DIR=$PWD/out cargo build", "cd {rust} && CARGO_TARGET_DIR=${{PWD}}/target cargo test",
    "cd {main} && CARGO_TARGET_DIR=target cargo build", "cd {main} && export CARGO_TARGET_DIR=$PWD/t && cargo build",
    "T={main}/t; CARGO_TARGET_DIR=$T cargo build", "cd {plain} && cd {main} && cargo build",
]
ALLOW = [
    "CARGO_TARGET_DIR={shared} cargo build", "pgtest env CARGO_TARGET_DIR={shared} cargo test",
    "CARGO_TARGET_DIR=~/.cache/plangraph/cargo-target cargo build", "cargo build --target-dir {shared}/sub",
    "cd {main} && CARGO_TARGET_DIR={shared} cargo build", "cd {main} && pgtest cargo build --target-dir $HOME/.cache/plangraph/cargo-target",
    "cd {main} && CARGO_TARGET_DIR=$HOME/.cache/plangraph/cargo-target cargo build",
    "cargo -C {rust} build --target-dir {shared}", "cargo build --manifest-path {rust}/Cargo.toml --target-dir {shared}",
    "env -S 'CARGO_TARGET_DIR={shared} cargo build'", "cd {main} && cargo fmt --check", "cd {main} && cargo --version",
    "cd {main} && cargo metadata", "cd {main} && cargo clean", "cd {main} && echo cargo build", "cd {main} && git status",
    "cd {main} && cd /tmp && cargo build", "cd {main} && cd {plain} && cargo build", "bash -c 'cd {main}; true'; cargo build",
    "cargo build", "pgtest cargo test", "cd {plain} && cargo build", "cargo build --manifest-path {plain}/Cargo.toml",
    "cargo -C {plain} build", "env -C {plain} cargo build", "cargo build --target-dir {tmp}/elsewhere",
    "cd {main} && CARGO_TARGET_DIR=$(mktemp -d) cargo build", "cd {main} && unset CARGO_TARGET_DIR && echo ok",
]


@pytest.mark.parametrize("command", DENY_FROM_MAIN)
def test_cargo_target_inside_main_checkout_denied_from_main(guard, cargo_env, command):
    reason = _cargo(guard, cargo_env, command, cargo_env.rust)
    assert reason and "cargo" in reason and "shared target" in reason, command


@pytest.mark.parametrize("command", DENY_FROM_OUTSIDE)
def test_cargo_target_inside_main_checkout_denied_from_outside(guard, cargo_env, command):
    reason = _cargo(guard, cargo_env, command, cargo_env.plain)
    assert reason and "shared target" in reason, command


@pytest.mark.parametrize("command", ALLOW)
def test_cargo_target_outside_main_checkout_allowed(guard, cargo_env, command):
    assert _cargo(guard, cargo_env, command, cargo_env.plain) is None, command


def test_cargo_environment_target_is_shared_allowed_in_main(guard, cargo_env, monkeypatch):
    monkeypatch.setenv("CARGO_TARGET_DIR", str(cargo_env.shared))
    for command in ("cargo build", "pgtest cargo test", "cd {main} && cargo build"):
        assert _cargo(guard, cargo_env, command, cargo_env.rust) is None, command
    monkeypatch.setenv("CARGO_TARGET_DIR", str(cargo_env.main / "rust" / "target"))
    assert _cargo(guard, cargo_env, "cargo build", cargo_env.plain) is not None
    assert _cargo(guard, cargo_env, "env -u CARGO_TARGET_DIR cargo build", cargo_env.plain) is None


def test_cargo_default_target_symlink_is_resolved(guard, cargo_env):
    """The default target is <project>/target; where a symlink there leads decides, not the project dir."""
    (cargo_env.plain / "target").symlink_to(cargo_env.main / "rust" / "target")
    assert _cargo(guard, cargo_env, "cargo build", cargo_env.plain) is not None
    assert _cargo(guard, cargo_env, "cd {plain} && pgtest cargo test", cargo_env.tmp) is not None
    (cargo_env.plain / "target").unlink()
    (cargo_env.plain / "target").symlink_to(cargo_env.shared)
    assert _cargo(guard, cargo_env, "cargo build", cargo_env.plain) is None
    (cargo_env.rust / "target").symlink_to(cargo_env.shared)
    assert _cargo(guard, cargo_env, "cargo build", cargo_env.rust) is None


def test_cargo_target_under_claude_worktrees_denied(guard, cargo_env):
    work = cargo_env.main / ".claude" / "worktrees" / "lane"
    (work / "rust").mkdir(parents=True)
    (work / "rust" / "Cargo.toml").write_text("[workspace]\n")
    assert _cargo(guard, cargo_env, "cargo build", work / "rust") is not None
    assert _cargo(guard, cargo_env, "cd /tmp && CARGO_TARGET_DIR=" + str(work) + "/t cargo build", cargo_env.tmp)
    assert _cargo(guard, cargo_env, "CARGO_TARGET_DIR={shared} cargo build", work / "rust") is None


def test_cargo_target_unresolvable_shell_state_is_not_denied(guard, cargo_env):
    assert _cargo(guard, cargo_env, "cd $UNSET_DIR && cargo build", cargo_env.tmp) is None
    assert _cargo(guard, cargo_env, "cd $(pwd) && cargo build", cargo_env.rust) is None


def test_cargo_target_rule_through_the_hook(cargo_env):
    env = {k: v for k, v in os.environ.items() if not k.startswith("CARGO_")}
    for command, code in (("pgtest cargo test", 2), ("cargo test --target-dir " + str(cargo_env.shared), 0)):
        result = subprocess.run([sys.executable, "-I", str(HOOK)], env=env, timeout=30, text=True, capture_output=True,
                                input=json.dumps({"cwd": str(cargo_env.rust), "tool_name": "Bash",
                                                  "tool_input": {"command": command}}))
        assert result.returncode == code, result.stderr


def test_cargo_denial_names_host_shared_target(guard, cargo_env, monkeypatch):
    custom = cargo_env.tmp / "mounted-target"
    monkeypatch.setenv("PLANGRAPH_CARGO_TARGET_DIR", str(custom))
    reason = guard.check("cargo build", cwd=cargo_env.main)
    assert str(custom) in reason
    assert guard.check(f"cargo build --target-dir {custom}", cwd=cargo_env.main) is None
    # Naming a protected directory as the host target does not exempt it.
    monkeypatch.setenv("PLANGRAPH_CARGO_TARGET_DIR", str(cargo_env.main / "target"))
    assert "DENIED" in guard.check("cargo build", cwd=cargo_env.main)


@pytest.mark.parametrize("source", ["ancestor", "nearest", "legacy", "home", "home-default",
                                    "file", "inline", "repeat", "flag", "environment", "config-over-env",
                                    "target-env-over-config"])
def test_cargo_target_matches_metadata(guard, cargo_env, monkeypatch, source):
    env = cargo_env
    protected = env.main / "target"

    def config(path, value):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(f"[build]\ntarget-dir = {json.dumps(str(value))}\n")

    local = env.plain / ".cargo"
    args, target = [], protected
    if source == "ancestor":
        config(env.tmp / ".cargo/config.toml", protected.relative_to(env.tmp))
    elif source == "nearest":
        config(env.tmp / ".cargo/config.toml", protected)
        config(local / "config.toml", env.shared)
        target = env.shared
    elif source == "legacy":
        config(local / "config.toml", env.shared)
        config(local / "config", "../code/proj/target")
    elif source.startswith("home"):
        home = env.tmp / "custom-cargo-home" if source == "home" else env.tmp / "home/.cargo"
        if source == "home":
            monkeypatch.setenv("CARGO_HOME", str(home))
        config(home / "config.toml", protected)
    elif source == "file":
        config(local / "extra.toml", "../code/proj/target")
        args = ["--config", ".cargo/extra.toml"]
    elif source in ("inline", "repeat", "flag", "config-over-env", "target-env-over-config"):
        config(local / "config.toml", env.shared)
        if source == "repeat":
            args = ["--config", f'build.target-dir="{env.shared}"']
        args += [f'--config=build.target-dir="{protected}"']
        if source == "config-over-env":
            monkeypatch.setenv("CARGO_BUILD_TARGET_DIR", str(env.shared))
        if source == "target-env-over-config":
            monkeypatch.setenv("CARGO_TARGET_DIR", str(env.shared))
        if source in ("flag", "target-env-over-config"):
            target = env.shared
    else:
        config(local / "config.toml", protected)
        monkeypatch.setenv("CARGO_BUILD_TARGET_DIR", str(env.shared))
        target = env.shared

    result = subprocess.run(["cargo", *args, "metadata", "--offline", "--no-deps", "--format-version=1"],
                            cwd=env.plain, check=True, capture_output=True, text=True, timeout=30)
    metadata_target = Path(json.loads(result.stdout)["target_directory"]).resolve()
    assert metadata_target == (protected if source == "flag" else target)
    flag = ["--target-dir", str(target)] if source == "flag" else []
    reason = guard.check(shlex.join(["cargo", "build", *args, *flag]), cwd=env.plain)
    if target == protected:
        assert reason and str(metadata_target) in reason
    else:
        assert reason is None


@pytest.mark.parametrize(("command", "denied"), [
    ("cd {main}; (cd {plain}); cargo build", True),
    ("cd {main}; echo $(cd {plain}); cargo build", True),
    ("cd {main}; echo `cd {plain}`; cargo build", True),
    ("cd {main}; cat <(cd {plain}); cargo build", True),
    ("cd {main}; cd {plain} | cat; cargo build", True),
    ("cd {main}; cd {plain} & cargo build", True),
    ("cd {main}; {{ cd {plain}; }} | cat; cargo build", True),
    ("cd {main}; false && export CARGO_TARGET_DIR={shared}; cargo build", True),
    ("cd {main}; true || export CARGO_TARGET_DIR={shared}; cargo build", True),
    ("cd {main}; if maybe; then cd {plain}; fi; cargo build", True),
    ("cd {main}; if maybe; then cd {plain}; else :; fi; cargo build", True),
    ("cd {main}; while maybe; do cd {plain}; done; cargo build", True),
    ("cd {main}; while true; do break; cd {plain}; done; cargo build", True),
    ("cd {main}; until false; do cd {plain}; break; done; cargo build", False),
    ("(cd {main}; cargo build)", True),
    ("echo $(cd {main}; cargo build)", True),
    ("cd {main}; {{ cd {plain}; }}; cargo build", False),
    ("(cd {main}); cargo build", False),
    ("cd {main}; true && export CARGO_TARGET_DIR={shared}; cargo build", False),
    ("cd {main}; false &&\nexport CARGO_TARGET_DIR={shared}; cargo build", True),
    ("cd {main}; if true; then echo $(cd {plain}); else cd {plain}; fi; cargo build", True),
    ("cd {main}; if false; then cd {plain}; elif true; then :; fi; cargo build", True),
    ("cd {main}; while maybe; do cd {plain}; done; true && cargo build", True),
    ("cd {main}; if false; then cargo build; fi", False),
    ("cd {main}; if maybe; then cd {plain}; else cd {tmp}; fi; cargo build", False),
])
def test_cargo_shell_control_flow(guard, cargo_env, command, denied):
    reason = _cargo(guard, cargo_env, command, cargo_env.plain)
    assert (reason is not None) == denied
    if denied:
        assert "would write its target" in reason


@pytest.mark.parametrize(("command", "cwd", "denied"), [
    ("CARGO_TARGET_DIR={main}/target bash -c 'cargo build'", "plain", True),
    ("CARGO_TARGET_DIR={shared} bash -c 'cargo build'", "main", False),
    ("env -C {main} bash -c 'cargo build'", "plain", True),
    ("env -C {plain} bash -c 'cargo build'", "main", False),
    ("env -S 'bash -c \"cargo build\"'", "main", True),
    ("T={main}/target; eval 'CARGO_TARGET_DIR=$T cargo build'", "plain", True),
    ("eval 'cd {main}'; cargo build", "plain", True),
    ("CARGO_TARGET_DIR={shared} eval 'cargo build'; cargo build", "main", True),
])
def test_cargo_nested_shell_context(guard, cargo_env, command, cwd, denied):
    reason = _cargo(guard, cargo_env, command, getattr(cargo_env, cwd))
    assert (reason is not None) == denied
    if denied:
        assert "would write its target" in reason


@pytest.mark.parametrize("command", [
    "export -n CARGO_TARGET_DIR; cargo build",
    "declare +x CARGO_TARGET_DIR; cargo build",
    "unset CARGO_TARGET_DIR; CARGO_TARGET_DIR={shared}; cargo build",
    "env -uCARGO_TARGET_DIR cargo build", "env -iuCARGO_TARGET_DIR cargo build",
    "env -iC{main} cargo build", "env -u CARGO_TARGET_DIR cargo build",
])
def test_cargo_removing_export_reverts_to_checkout(guard, cargo_env, monkeypatch, command):
    monkeypatch.setenv("CARGO_TARGET_DIR", str(cargo_env.shared))
    reason = _cargo(guard, cargo_env, command, cargo_env.main)
    assert reason and "would write its target" in reason
