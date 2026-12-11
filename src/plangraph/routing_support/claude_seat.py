"""Tool scope of a Claude harness run.

Sonnet permits test commands only when its sandbox can start. Even an allowed
test command runs code from the reviewed checkout.
"""

import json
import os
import re
import shlex
import shutil
import socket
import subprocess
import sys
import time
from importlib.resources import files
from pathlib import Path
from tempfile import mkdtemp

READ_TOOLS = "Read,Grep,Glob"
REVIEW_TOOLS = READ_TOOLS + ",Bash(python3 -m pytest -q *)"
REVIEW_DENIED = ("Write,Edit,Bash(python3 -m pytest -q -*),Bash(python3 -m pytest -q * -*),"
                 "Bash(python3 -m pytest -q /*),Bash(*..*),Bash(*$*),Bash(*`*),"
                 "Bash(*\"*),Bash(*'*),Bash(*\\*)")

_PYTEST = ("pytest", "python3 -m pytest")
_CARGO_TEST = ("cargo test -p", "cargo test --manifest-path rust/Cargo.toml -p")
_FAST_CHECKS = "plangraph fast-checks --base"
_SANDBOX_CACHE_SECONDS = 600


def _review_command(command, worktree):
    if not re.fullmatch(r"[A-Za-z0-9_./: =+-]+", command):
        return False
    command = " ".join(command.split())
    for prefix in _PYTEST:
        if command.startswith(prefix + " "):
            args = iter(command.removeprefix(prefix + " ").split())
            paths = []
            for arg in args:
                if arg in {"-q", "-x", "-v", "--disable-warnings"}:
                    continue
                if arg == "-k" and re.fullmatch(r"[A-Za-z0-9_]+", next(args, "")):
                    continue
                # Judge the literal text: str(Path) uses backslashes on Windows.
                name = arg.partition("::")[0]
                if (not re.fullmatch(r"tests/[A-Za-z0-9_./-]+\.py", name)
                        or ".." in name.split("/")):
                    return False
                paths.append(worktree / name)
            return bool(paths) and all(
                path.resolve().is_relative_to(worktree) and path.is_file() for path in paths
            )
    for prefix in _CARGO_TEST:
        if command.startswith(prefix + " "):
            return bool(re.fullmatch(
                r"[A-Za-z0-9][A-Za-z0-9_-]*(?: --(?:lib|locked|offline)| --test [A-Za-z0-9_-]+)*"
                r"(?: [A-Za-z0-9_:]+)?(?: -- --(?:exact|nocapture))?",
                command.removeprefix(prefix + " "),
            ))
    return bool(re.fullmatch(re.escape(_FAST_CHECKS) + r" [0-9a-f]{40}", command))


def _review_bash_hook(worktree):
    """Block shell invocations outside the scoped test policy."""
    try:
        payload = json.load(sys.stdin)
        tool = payload["tool_input"]
        current = Path(payload["cwd"]).resolve(strict=True)
        if (payload["hook_event_name"] == "PreToolUse" and payload["tool_name"] == "Bash"
                and current == worktree and Path.cwd().resolve() == worktree
                and not tool.get("run_in_background") and not tool.get("dangerouslyDisableSandbox")
                and _review_command(tool["command"], worktree)):
            return 0
    except (OSError, RuntimeError, TypeError, ValueError, KeyError, AttributeError):
        pass
    print("Review Bash permits only scoped foreground tests in the review checkout.",
          file=sys.stderr)
    return 2


def _smoke_sandbox(command):
    try:
        return subprocess.run(command, cwd="/", env={}, stdin=subprocess.DEVNULL,
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                              timeout=3).returncode == 0
    except (OSError, subprocess.TimeoutExpired):
        return False


def sandbox_available(env):
    """Reuse a host smoke result across the short-lived launch adapters."""
    if sys.platform == "linux":
        # A relative PATH entry could resolve to a program from the review checkout.
        search = os.pathsep.join(part for part in env.get("PATH", os.defpath).split(os.pathsep)
                                 if os.path.isabs(part))
        bwrap = shutil.which("bwrap", path=search) if search else None
        socat = shutil.which("socat", path=search) if search else None
        if not bwrap or not socat:
            return False
        command = [bwrap, "--unshare-pid", "--unshare-net", "--ro-bind", "/", "/",
                   "--proc", "/proc", "--", "/bin/true"]
        dependencies = [bwrap, socat]
    elif sys.platform == "darwin":
        dependencies = ["/usr/bin/sandbox-exec"]
        command = [dependencies[0], "-p", "(version 1) (allow default) (deny network*)", "/usr/bin/true"]
    else:
        return False

    import fcntl

    # Recheck after an install or policy change. The lock makes simultaneous launches
    # share one probe, and a cache I/O failure leaves the actual smoke check available.
    available = None
    try:
        key = [socket.gethostname(), command,
               [[path, os.stat(path).st_mtime_ns] for path in dependencies]]
        cache_root = Path(os.environ.get("XDG_CACHE_HOME", ""))
        if not cache_root.is_absolute():
            cache_root = Path.home() / ".cache"
        cache = cache_root / "plangraph" / "claude-sandbox.json"
        cache.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        fd = os.open(cache, os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW, 0o600)
        with os.fdopen(fd, "r+", encoding="utf-8") as stream:
            fcntl.flock(stream, fcntl.LOCK_EX)
            if 0 <= time.time() - os.fstat(fd).st_mtime < _SANDBOX_CACHE_SECONDS:
                try:
                    saved = json.loads(stream.read(16 * 1024))
                except ValueError:
                    saved = None
                if isinstance(saved, dict) and saved.get("key") == key and type(saved.get("ok")) is bool:
                    return saved["ok"]
            available = _smoke_sandbox(command)
            stream.seek(0)
            stream.write(json.dumps({"key": key, "ok": available}))
            stream.truncate()
            return available
    except OSError:
        return _smoke_sandbox(command) if available is None else available


WRITER_ROLES = ("implement", "fix")
#: A writer edits and commits in its own worktree. Headless runs cannot ask, so a Bash
#: command outside this list is denied; the deny list wins over any allow rule.
WRITER_TOOLS = (READ_TOOLS + ",Edit,Write,Bash(git status*),Bash(git diff*),Bash(git log*),"
                "Bash(git show *),Bash(git rev-parse *),Bash(git add *),Bash(git commit *),"
                "Bash(python3 -m pytest *),Bash(cargo test *),Bash(cargo check *),"
                "Bash(cargo fmt*),Bash(cargo clippy *)")
WRITER_DENIED = ("Bash(git push*),Bash(git config*),Bash(git reset*),Bash(git rebase*),"
                 "Bash(git checkout*),Bash(git switch*),Bash(git worktree*),Bash(*--no-verify*),"
                 "Bash(git commit -n*),Bash(git commit * -n*)")
#: The run's own git identity (git_guard.writer_launch): the no-change check and the
#: Writer attribution read it, and the claude env allowlist would drop it.
WRITER_IDENTITY_ENV = ("GIT_AUTHOR_NAME", "GIT_AUTHOR_EMAIL", "GIT_COMMITTER_NAME", "GIT_COMMITTER_EMAIL")


def writer_identity(env) -> dict[str, str]:
    """The git author and committer names of ``env`` (a launch's extra env), nothing else."""
    return {name: value for name, value in (env or {}).items() if name in WRITER_IDENTITY_ENV}


def claude_access_args(role: str, tool_mode: str = "tools") -> list[str]:
    """Permission flags of a Claude run: writers edit and commit, reviews read and test, the rest plan."""
    if role in WRITER_ROLES:
        return ["--permission-mode", "acceptEdits", "--allowedTools", WRITER_TOOLS,
                "--disallowedTools", WRITER_DENIED, "--strict-mcp-config", "--mcp-config",
                str(files("plangraph").joinpath("config/empty-mcp.json"))]
    if role != "review":
        return ["--permission-mode", "plan"]
    return ["--permission-mode", "default", "--setting-sources", "user",
            "--allowedTools", REVIEW_TOOLS, "--disallowedTools", REVIEW_DENIED,
            "--tools", "" if tool_mode == "prompt-only" else READ_TOOLS + ",Bash",
            "--strict-mcp-config", "--mcp-config",
            str(files("plangraph").joinpath("config/empty-mcp.json")),
            "--disable-slash-commands"]


def _checkout_interpreter(paths, checkout):
    """Check executable, bin, venv and pyvenv.cfg paths without starting Python."""
    try:
        for path in paths:
            path = Path(path).absolute()
            binary = path.resolve()
            bins = (path.parent, binary.parent)
            roots = (*bins, *(directory.parent for directory in bins))
            if path.is_relative_to(checkout) or any(
                    candidate.resolve().is_relative_to(checkout) for candidate in (binary, *roots)):
                return True
            for root in roots:
                config = root / "pyvenv.cfg"
                if config.resolve().is_relative_to(checkout):
                    return True
                if not config.is_file():
                    continue
                with config.open(encoding="utf-8") as stream:
                    for line in stream:
                        key, _, value = line.partition("=")
                        if key.strip().lower() in {"home", "prefix"}:
                            if (root / value.strip()).resolve().is_relative_to(checkout):
                                return True
    except (OSError, UnicodeError, RuntimeError, ValueError):
        return True
    return False


def _read_only_review(argv, job_id, event, note):
    """Remove the shell from a Sonnet seat that cannot safely run scoped tests."""
    for flag, value in [
        ("--allowedTools", READ_TOOLS), ("--disallowedTools", "Write,Edit,Bash,mcp__*"),
        ("--tools", READ_TOOLS),
    ]:
        argv[argv.index(flag) + 1] = value
    argv.extend(["--restricted", "--append-system-prompt",
                 "Review with Read, Grep and Glob. Skip requests to run commands or tests. "
                 f"Write this exact standalone line: TESTS: none: {note}"])
    return {"event": event, "host": socket.gethostname(), "python_job_id": job_id}


def configure_review_tests(argv, env, leg, role, run_dirs, job_id, *,
                           worktree=None, review_target=None):
    """Apply Sonnet's review profile and return the read-only fallback event, if any."""
    from plangraph.planner.legs import REVIEW_SONNET

    if role != "review" or leg is None or leg.id != REVIEW_SONNET or leg.tool_mode != "tools":
        return
    argv[argv.index("--permission-mode") + 1] = "dontAsk"
    argv[argv.index("--setting-sources") + 1] = ""
    checkout = Path(worktree or Path.cwd()).resolve()
    for name in ("PYTHONHOME", "PYTHONPATH", "PYTHONSTARTUP"):
        env.pop(name, None)
    search = [part for part in env.get("PATH", os.defpath).split(os.pathsep) if os.path.isabs(part)]
    bins = (Path(sys.prefix) / "bin", Path(__file__).resolve().parents[3] / ".venv/bin")
    service_bin = next((directory for directory in bins if (directory / "pytest").is_file()), None)
    if service_bin:
        search.insert(0, str(service_bin.absolute()))
    path = os.pathsep.join(search)
    interpreters = [sys.executable, *(candidate for command in ("python3", "pytest")
                                      if (candidate := shutil.which(command, path=path)))]
    if service_bin:
        interpreters.extend((service_bin / "python3", service_bin / "pytest"))
    if _checkout_interpreter(interpreters, checkout):
        return _read_only_review(argv, job_id, "checkout_interpreter_refused",
                                 "Python startup resolves into the review checkout")
    if not sandbox_available({**env, "PATH": path}):
        return _read_only_review(argv, job_id, "sandbox_unavailable",
                                 f"sandbox unavailable on {socket.gethostname()}")
    env["PATH"] = path
    target = Path(review_target).resolve() if review_target else None
    scratch = Path(mkdtemp(prefix="plangraph-claude-review-",
                           dir=target.parent if target else None)).resolve()
    run_dirs[job_id] = scratch
    target = target or (scratch / "cargo-target")
    target.mkdir(exist_ok=True)
    env.update(CARGO_TARGET_DIR=str(target), CARGO_BUILD_BUILD_DIR=str(target),
               CLAUDE_CODE_TMPDIR=str(scratch),
               TMPDIR=str(scratch), PYTHONDONTWRITEBYTECODE="1",
               PYTEST_ADDOPTS="-p no:cacheprovider", CARGO_NET_OFFLINE="true",
               GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
    hook = shlex.join([sys.executable, "-I", str(Path(__file__).resolve()),
                       "--review-bash", str(checkout)])
    credentials = ["~/.aws", "~/.ssh", "~/.gnupg", "~/.config", "~/.claude",
                   "~/.claude.json", "~/.git-credentials", "~/.netrc"]
    if config := env.get("CLAUDE_CONFIG_DIR"):
        credentials.append(str(Path(config).resolve()))
    writable = [str(scratch)]
    if review_target:
        # The service's private build directory also holds the fast-checks pool lease.
        private_build = target.parent == checkout.parent / "build"
        writable.append(str(target.parent if private_build else target))
    env["PLANGRAPH_CARGO_TARGET_DIR"] = str(target)
    settings = {
        "permissions": {
            "allow": READ_TOOLS.split(",") + [
                f"Bash({prefix} *)" for prefix in (*_PYTEST, *_CARGO_TEST, _FAST_CHECKS)
            ],
            "deny": ["Write", "Edit"],
        },
        "hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": [
            {"type": "command", "command": hook, "onFailure": "block"},
        ]}]},
        "sandbox": {
            "enabled": True, "failIfUnavailable": True, "allowUnsandboxedCommands": False,
            "autoAllowBashIfSandboxed": False, "excludedCommands": [],
            "filesystem": {"denyWrite": ["."], "allowWrite": writable, "denyRead": credentials},
        },
    }
    for flag in ("--allowedTools", "--disallowedTools"):
        index = argv.index(flag)
        del argv[index:index + 2]
    argv.extend(["--restricted", "--settings", json.dumps(settings), "--append-system-prompt",
                 "Use Read, Grep and Glob to inspect the repository. Run scoped tests from the "
                 "review checkout, for example pytest -q tests/test_example.py or "
                 "cargo test --manifest-path rust/Cargo.toml -p CRATE TEST_FILTER. "
                 "Use one foreground command at a time with unquoted arguments. "
                 "Include the command and its verbatim summary on a standalone TESTS: line. "
                 "If no test ran, write TESTS: none: followed by the reason."])


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "--review-bash":
        sys.exit(_review_bash_hook(Path(sys.argv[2])))
    sys.exit(2)
