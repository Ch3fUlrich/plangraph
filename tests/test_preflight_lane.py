"""Push preflight checks affected Rust crates and keeps pytest in its separate family."""
from pathlib import Path
import os
import re
import shutil
import subprocess
import sys

import pytest

from test_preflight import fake_runner, preflight, repo  # noqa: F401

RUSTUP_HOME = os.environ.get("RUSTUP_HOME", str(Path.home() / ".rustup"))
CARGO = [["cargo", "fmt", "--check"], ["cargo", "clippy", "-p", "x", "--all-targets", "--", "-D", "warnings"], ["cargo", "test", "-p", "x"]]


def names(calls):
    return [c[0][1] if c[0][0] == "cargo" else Path(c[0][1]).name for c in calls]


def nextest_config(repo):
    config = repo / "rust/.config/nextest.toml"
    config.parent.mkdir(parents=True)
    config.write_text(
        '[profile.default]\n'
        'slow-timeout = { period = "2s", terminate-after = 1, grace-period = "1s" }\n'
    )
    return config


def test_lane_runs_scrub_policy_skill_lint_and_cargo_fmt_only(repo, monkeypatch, capsys):
    calls = fake_runner(monkeypatch)
    monkeypatch.setattr(preflight, "rust_commands", lambda *a: [list(CARGO[0]), list(CARGO[2])])
    assert preflight.main(["--base", "HEAD", "--lane"], repo) == 0
    ran = names(calls)
    assert "scrub_check.py" in ran and "check_file_size.py" in ran and "check_new_code_lang.py" in ran
    assert "check_changelog_docs.py" in ran and "ci_commit_gate.py" in ran and "skill-rules.py" in ran
    assert "fmt" in ran
    assert "test" not in ran and "nextest" not in ran and "affected_tests.py" not in ran
    assert "SKIP tests" in capsys.readouterr().out


def test_lane_runs_scrub_policy_skill_lint_and_rust_lints_without_tests(repo, monkeypatch, capsys):
    calls = fake_runner(monkeypatch)
    config = nextest_config(repo)
    monkeypatch.setattr(preflight, "rust_commands", lambda *a: [list(c) for c in CARGO])
    assert preflight.main(["--base", "HEAD", "--lane"], repo) == 0
    ran = names(calls)
    assert "scrub_check.py" in ran and "check_file_size.py" in ran and "check_new_code_lang.py" in ran
    assert "check_changelog_docs.py" in ran and "ci_commit_gate.py" in ran and "skill-rules.py" in ran
    assert config.is_file() and "fmt" in ran and "clippy" in ran
    assert "nextest" not in ran and "test" not in ran and "affected_tests.py" not in ran
    assert "SKIP tests" in capsys.readouterr().out


@pytest.mark.parametrize("lane", [[], ["--lane"]])
@pytest.mark.parametrize(("reason", "accepted"), [("", False), ("# reason: builds a crate\n", True)])
def test_preflight_requires_a_reason_for_timeout_exemptions(repo, monkeypatch, capsys, lane, reason, accepted):
    calls = fake_runner(monkeypatch)
    config = nextest_config(repo)
    config.write_text(config.read_text() + f"""
{reason}[[profile.default.overrides]]
filter = 'test(=blocked)'
slow-timeout = {{ period = "2s", on-timeout = "pass" }}
""")
    monkeypatch.setattr(preflight, "rust_commands", lambda *a: [list(CARGO[2])])
    assert preflight.main(["--base", "HEAD", "--fast", *lane], repo) == int(not accepted)
    assert ("timeout override requires a nonempty # reason:" in capsys.readouterr().out) is not accepted
    assert any(cmd[:3] == ["cargo", "nextest", "run"] for cmd, _, _ in calls) is (accepted and not lane)


@pytest.mark.parametrize("mode", ["--fast", "--lane"])
@pytest.mark.parametrize(("contents", "reason"), [
    (None, "cannot remove the shared nextest deadline config"),
    ("[profile.default\n", "invalid nextest config:"),
])
def test_preflight_refuses_a_removed_or_malformed_nextest_config(repo, monkeypatch, capsys, mode, contents, reason):
    config = nextest_config(repo)
    # Give the Rust selector a package without enabling the separate pg-policy build.
    package = repo / "rust/example"
    (package / "src").mkdir(parents=True)
    (package / "src/lib.rs").touch()
    (package / "Cargo.toml").write_text('[package]\nname = "example"\nversion = "0.1.0"\n')
    git = ["git", "-C", str(repo), "-c", "user.name=Test", "-c", "user.email=test@example.invalid"]
    subprocess.run([*git, "add", "."], check=True)
    subprocess.run([*git, "commit", "-qm", "valid nextest config"], check=True)
    if contents is None:
        config.unlink()
    else:
        config.write_text(contents)
    subprocess.run([*git, "commit", "-qam", "break nextest config"], check=True)

    calls = fake_runner(monkeypatch)
    which = shutil.which
    monkeypatch.setattr(shutil, "which", lambda name, **options: (
        sys.executable if name == "cargo" else which(name, **options)))

    assert preflight.main(["--base", "HEAD~1", mode], repo) == 1
    assert f"rust: FAIL: {reason}" in capsys.readouterr().out
    assert not any(command[0] == "cargo" for command, _, _ in calls)


def test_standard_rust_plan_retains_selected_workspace_doctests(repo, monkeypatch):
    config = nextest_config(repo)
    rust = repo / "rust"
    (rust / "Cargo.toml").write_text('[workspace]\nmembers = ["library", "binary"]\n')
    for name, source in (("library", "lib.rs"), ("binary", "main.rs")):
        (rust / name / "src").mkdir(parents=True)
        (rust / name / "src" / source).touch()
        (rust / name / "Cargo.toml").write_text(f'[package]\nname = "{name}"\nversion = "0.1.0"\n')
    monkeypatch.setattr(preflight, "changed_rust_paths", lambda *a: ["rust/Cargo.toml"])
    plan = preflight.rust_commands(repo, "base", "head", doctests=True)
    execution = preflight.rust_execution_commands(plan, config, lane=False)
    assert [c for c in execution if c[:2] == ["cargo", "test"]] == [
        ["cargo", "test", "--doc", "-p", "library"],
    ]
    assert next(c for c in execution if c[:3] == ["cargo", "nextest", "run"])[-4:] == [
        "-p", "binary", "-p", "library",
    ]


@pytest.fixture
def nextest_hang_repo(repo, monkeypatch):
    nextest_config(repo)
    (repo / "rust/src").mkdir()
    (repo / "rust/Cargo.toml").write_text(
        '[package]\nname = "preflight-hang-fixture"\nversion = "0.1.0"\nedition = "2021"\n')
    (repo / "rust/src/lib.rs").write_text(r"""
#[test]
fn hangs_with_child() {
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "sleeping_child", "--nocapture"])
        .spawn()
        .unwrap();
    std::fs::write("child.pid", child.id().to_string()).unwrap();
    assert!(child.wait().unwrap().success());
}

#[test]
#[ignore]
fn sleeping_child() {
    // Capture the stack in the child thread before nextest terminates the test group.
    eprintln!(
        "Child hang stack (pid {}):\n{}",
        std::process::id(),
        std::backtrace::Backtrace::force_capture(),
    );
    std::thread::sleep(std::time::Duration::from_secs(15));
}
""")
    subprocess.run(["git", "-C", str(repo), "add", "."], check=True)
    subprocess.run(["git", "-C", str(repo), "-c", "user.name=Test", "-c",
                    "user.email=test@example.invalid", "commit", "-qm", "hang fixture"], check=True)
    toolchain = Path(preflight.__file__).resolve().parents[1] / "rust-toolchain.toml"
    (repo / toolchain.name).write_bytes(toolchain.read_bytes())
    monkeypatch.setenv("RUSTUP_HOME", RUSTUP_HOME)
    monkeypatch.setenv("CARGO_BUILD_JOBS", "1")
    monkeypatch.setenv("CARGO_NET_OFFLINE", "true")
    real_run = preflight.run
    fake_runner(monkeypatch)
    fake_run = preflight.run
    monkeypatch.setattr(preflight, "running_disk_refusal", lambda _: None)
    monkeypatch.setattr(preflight, "trim_shared_target", lambda _: None)
    monkeypatch.setattr(preflight, "run", lambda command, cwd, env: (
        real_run(command, cwd, env) if command[:3] == ["cargo", "nextest", "run"]
        else fake_run(command, cwd, env)))
    return repo


def assert_nextest_hang(repo, capsys, mode):
    status = preflight.main(["--base", "HEAD~1", mode], repo)
    output = capsys.readouterr().out
    assert status == 1, output
    assert output.count("HUNG preflight-hang-fixture::hangs_with_child") == 1, output
    elapsed = re.search(
        r"(?m)^ *TIMEOUT +\[ *([\d.]+)s\] +(?:\( *\d+/ *\d+\) +)?"
        r"preflight-hang-fixture +hangs_with_child *$", output)
    assert elapsed and 2 <= float(elapsed[1]) <= 3, output
    pid = (repo / "rust/child.pid").read_text()
    stat = Path("/proc") / pid / "stat"
    # Subreaping belongs to the host's PID 1. A zombie can no longer run.
    try:
        state = stat.read_text().rsplit(")", 1)[1].split()[0]
    except FileNotFoundError:
        state = None
    assert state in (None, "Z"), f"child pid {pid} is still in state {state}\n{output}"
    return output, pid, state


@pytest.mark.skipif(sys.platform != "linux" or not shutil.which("cargo-nextest"),
                    reason="requires Linux and the pinned nextest tool on PATH")
def test_lane_nextest_reports_a_timed_out_test_and_cleans_its_child(nextest_hang_repo, capsys):
    assert_nextest_hang(nextest_hang_repo, capsys, "--lane")


@pytest.mark.skipif(sys.platform != "linux" or not shutil.which("cargo-nextest"),
                    reason="requires Linux and the pinned nextest tool on PATH")
def test_preflight_nextest_reports_a_timed_out_test_and_cleans_its_child(nextest_hang_repo, capsys):
    output, pid, state = assert_nextest_hang(nextest_hang_repo, capsys, "--fast")
    assert any(line.startswith("FAIL rust ") for line in output.splitlines()), output
    header = f"Child hang stack (pid {pid}):"
    assert output.count(header) == 1, output
    trace = output.split(header, 1)[1]
    assert any(line.strip().partition(": ")[2] == "preflight_hang_fixture::sleeping_child"
               for line in trace.splitlines()), output
    print(output, end="")
    print(f"Child cleanup (pid {pid}): {state or 'absent'}")


def test_a_failing_lane_policy_check_still_fails_the_lane(repo, monkeypatch):
    fake_runner(monkeypatch, "skill-rules.py", "skill rule lint line too long\n")
    monkeypatch.setattr(preflight, "rust_commands", lambda *a: [])
    assert preflight.main(["--base", "HEAD", "--lane"], repo) == 1


def test_without_lane_the_full_family_set_is_unchanged(repo, monkeypatch):
    calls = fake_runner(monkeypatch)
    monkeypatch.setattr(preflight, "rust_commands", lambda *a: [list(c) for c in CARGO])
    assert preflight.main(["--base", "HEAD"], repo) == 0
    ran = names(calls)
    assert "clippy" in ran and "test" in ran and "affected_tests.py" in ran
    assert "skill-rules.py" not in ran


@pytest.mark.parametrize(("rust_source", "doc_lines", "refusal"), [
    ("pub fn answer() -> u8 { 42 }", 668, None),
    ("pub fn answer() -> u8 { return 42; }", 668, "clippy::needless_return"),
    ("pub fn answer() -> u8 { 42 }", 669, "669 lines > doc cap 668"),
])
def test_lane_checks_a_committed_range(repo, monkeypatch, capsys, rust_source, doc_lines, refusal):
    def git(*args):
        return subprocess.check_output(["git", "-C", str(repo), "-c", "user.name=Test",
                                        "-c", "user.email=test@example.invalid", *args], text=True).strip()

    base = git("rev-parse", "HEAD")
    (repo / "rust/src").mkdir(parents=True)
    (repo / "rust/Cargo.toml").write_text(
        '[package]\nname = "preflight-lane-fixture"\nversion = "0.1.0"\nedition = "2021"\n')
    (repo / "rust/src/lib.rs").write_text(rust_source.replace(" { ", " {\n    ").replace(" }", "\n}") + "\n")
    (repo / "docs").mkdir()
    (repo / "docs/SPAWNER.md").write_text("text\n" * doc_lines)
    git("add", ".")
    git("commit", "-qm", "fixture change")

    monkeypatch.setenv("RUSTUP_HOME", RUSTUP_HOME)
    toolchain = Path(preflight.__file__).resolve().parents[1] / "rust-toolchain.toml"
    (repo / toolchain.name).write_bytes(toolchain.read_bytes())
    real_run = preflight.run
    fake_runner(monkeypatch)
    fake_run = preflight.run
    monkeypatch.setattr(preflight, "running_disk_refusal", lambda _: None)
    monkeypatch.setattr(preflight, "trim_shared_target", lambda _: None)
    monkeypatch.setattr(preflight, "run", lambda command, cwd, env: (
        real_run(command, cwd, env) if command[:2] in (["cargo", "fmt"], ["cargo", "clippy"])
        or Path(command[1]).name == "check_file_size.py" else fake_run(command, cwd, env)))

    assert preflight.main(["--base", base, "--lane"], repo) == int(refusal is not None)
    output = capsys.readouterr().out
    assert "cargo fmt --check" in output
    assert "cargo clippy -p preflight-lane-fixture --all-targets -- -D warnings" in output
    if refusal:
        assert refusal in output
    if doc_lines > 668:
        assert "docs/SPAWNER.md" in output
