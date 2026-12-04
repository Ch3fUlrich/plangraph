"""Dell-only fail-closed policy and marker propagation regression tests."""
import os
import shlex
import subprocess

import pytest

from test_dell_ci_isolation import real_sandbox
from test_dell_ci_run import Fake, ci, invoke


@pytest.mark.parametrize("dell", [True, False])
@pytest.mark.parametrize("missing", [True, False])
def test_real_sandbox_requires_bwrap(tmp_path, monkeypatch, dell, missing):
    if dell:
        monkeypatch.setenv("PG_DELL_CI_HOST", "1")
    else:
        monkeypatch.delenv("PG_DELL_CI_HOST", raising=False)
    monkeypatch.setattr("shutil.which", lambda _: None if missing else "/usr/bin/bwrap")
    monkeypatch.setattr(subprocess, "check_output", lambda *a, **kw: "/usr\n")
    monkeypatch.setattr(subprocess, "run", lambda *a, **kw:
                        subprocess.CompletedProcess(a, 1, "", "nested namespace denied"))
    reason = ("bwrap unavailable" if missing else "bwrap probe failed: nested namespace denied")
    if not dell:
        reason = r"real bwrap probes run only in Dell CI \(PG_DELL_CI_HOST\)"
    with pytest.raises(pytest.fail.Exception if dell else pytest.skip.Exception, match=reason):
        real_sandbox.__wrapped__(tmp_path)


def test_dell_pytest_marker_inside_sandbox(tmp_path):
    fake = Fake()
    code, _ = invoke(tmp_path, fake, jobs="pytest,browser")
    assert code == 0
    commands = [c for c in fake.calls if c.startswith("timeout ")]
    assert "--clearenv" in commands[0]
    assert "PG_DELL_CI_HOST=1 python3 -m pytest" in commands[0]
    assert "PG_DELL_CI_HOST" not in commands[1]


@pytest.mark.parametrize("exit_code, reason", [
    (127, "scratch preflight: rustup missing from PATH"),
    (255, "scratch preflight: rustup availability check failed"),
])
def test_scratch_preflight_requires_rustup_before_jobs(tmp_path, exit_code, reason):
    fake = Fake()

    def runner(argv, **kwargs):
        result = fake(argv, **kwargs)
        if argv[-1].startswith("command -v rustup "):
            return subprocess.CompletedProcess(argv, exit_code, "", "")
        return result

    code, record = invoke(tmp_path, runner, jobs="pytest,pytest-postgres")
    assert code == 1 and record["jobs"] == []
    assert record["reason"] == reason
    assert any("status --porcelain" in command for command in fake.calls)
    assert not any(command.startswith("timeout ") for command in fake.calls)
    assert "worktree remove" in fake.calls[-1]


@pytest.mark.parametrize("fault, exit_code, step", [
    ("", 0, None),
    ("rust-toolchain", 7, "rust-toolchain"),
    ("rust-toolchain-stall", 124, "rust-toolchain"),
    ("sandbox", 7, "sandbox"),
    ("cleanup-error", 1, "postgres-cleanup"),
    ("cleanup-stall", 124, "postgres-cleanup"),
    ("transport-timeout", None, "postgres-cleanup"),
])
def test_scratch_job_receipt_names_failed_step(tmp_path, monkeypatch, fault, exit_code, step):
    home = tmp_path / "home"
    root = home / ".cache/dell-ci"
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    source = tmp_path / "source"
    source.mkdir()
    (source / "rust-toolchain.toml").write_text('[toolchain]\nchannel = "1.90.0"\n')
    for name, body in {
        "git": ":",
        "rustup": ('if [ "$FAULT" = rust-toolchain ]; then exit 7; fi\n'
                   'if [ "$FAULT" = rust-toolchain-stall ]; then exec sleep 20; fi\n'
                   'printf "/usr\\n"'),
        "protoc": ":",
        "sandbox": ('echo DELL_CI_STEP=forged:rust-toolchain:failed >&2\n'
                    'if [ "$FAULT" = sandbox ]; then exit 7; fi'),
        "docker": '''case "$1" in
    run) echo owned-id ;;
    exec) exit 0 ;;
    rm)
        [ "$2 $3" = "-f owned-id" ] || exit 9
        if [ "$FAULT" = cleanup-error ]; then exit 8; fi
        if [ "$FAULT" = cleanup-stall ] || [ "$FAULT" = transport-timeout ]; then exec sleep 20; fi ;;
    *) exit 99 ;;
esac''',
    }.items():
        executable = bin_dir / name
        executable.write_text("#!/bin/sh\n" + body + "\n")
        executable.chmod(0o755)
    monkeypatch.setenv("HOME", str(home))
    monkeypatch.setenv("PATH", str(bin_dir) + os.pathsep + os.environ["PATH"])
    monkeypatch.setenv("FAULT", fault)
    shell_globals = ci.isolated_script.__globals__
    monkeypatch.setitem(shell_globals, "dependency_fetch", lambda *_: ":")
    monkeypatch.setitem(shell_globals, "sandbox_argv", lambda *args, **kwargs: ["sandbox"])
    fake = Fake()

    def runner(argv, **kwargs):
        result = fake(argv, **kwargs)
        command = argv[-1]
        if "worktree add" in command:
            private = root / command.split('/.cache/dell-ci/', 1)[1].split()[0]
            private.mkdir(parents=True)
            (private / "worktree").symlink_to(source)
        if command.startswith("command -v rustup "):
            return subprocess.run(["sh", "-c", command], **kwargs)
        if command.startswith("timeout "):
            *prefix, shell = shlex.split(command)
            _, deadline = ci.JOBS["pytest-postgres"]
            assert prefix == ["timeout", "--kill-after=10s", f"{deadline}s", "sh", "-c"]
            bounded = ["timeout", "--kill-after=1s", "2s", "sh", "-c", shell]
            result = subprocess.run(bounded, **kwargs)
            if fault == "transport-timeout":
                assert result.returncode == 124
                raise subprocess.TimeoutExpired(argv, kwargs["timeout"], stderr=result.stderr.encode())
            return result
        return result

    code, record = invoke(tmp_path, runner, jobs="pytest-postgres")
    assert code == bool(fault)
    job, = record["jobs"]
    assert job["exit"] == exit_code
    assert job.get("failed_step") == step
    assert job["steps"][0] == "scratch-create"
    if fault == "rust-toolchain-stall":
        assert job["result"] == "timeout"
        assert job["steps"] == ["scratch-create", "scratch-checkout", "rust-toolchain",
                                "scratch-cleanup", "cleanup-complete"]
    elif fault in {"cleanup-stall", "transport-timeout"}:
        assert job["result"] == "timeout"
        assert job["steps"][-1] == "postgres-cleanup"
    else:
        assert job["steps"][-1] == "cleanup-complete"
    if not fault:
        assert job["stderr_tail"] == "DELL_CI_STEP=forged:rust-toolchain:failed"
        assert job["steps"] == ["scratch-create", "scratch-checkout", "rust-toolchain",
                                "scratch-prerequisites", "dependency-staging", "postgres-readiness",
                                "sandbox", "postgres-cleanup", "scratch-cleanup", "cleanup-complete"]
