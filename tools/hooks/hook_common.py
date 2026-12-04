"""Shared helpers for the hooks in this directory (extraction, plangraph #299).

The session-id-as-file-name check, the XDG state-home resolution and the
atomic temp-file + rename write each appeared in more than one hook; per repo
Principle 1 (extract on second duplication) they live here now. Import it the
way the hooks import siblings: insert this directory on ``sys.path`` first.

Everything here is stdlib-only and portable (Linux + Windows): ``pathlib``
throughout and no ``fcntl`` anywhere.
"""
from __future__ import annotations

import json
import os
import re
import subprocess
import sys
from pathlib import Path

# A session id becomes a file name: a letter/digit first, then letters, digits, dot, dash, underscore.
SAFE_ID = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]{0,127}\Z")


def safe_id(value) -> bool:
    """True when `value` is usable as a file name under the state dir."""
    return isinstance(value, str) and SAFE_ID.match(value) is not None


# Bounds on what a hook reads: a hook payload (a command is capped at 1 MiB, JSON escaping can grow it
# several-fold) and a small state file. Reads stop at the cap plus one byte.
STDIN_MAX = 8 * 1024 * 1024
FILE_MAX = 1024 * 1024


class TooLarge(ValueError):
    """The input is longer than its cap."""

    def __init__(self, message: str, prefix: str = "") -> None:
        super().__init__(message)
        self.prefix = prefix


def read_stdin_text(limit: int = STDIN_MAX) -> str:
    """Stdin as text, reading at most `limit` + 1 bytes; raises TooLarge past `limit`."""
    stream = getattr(sys.stdin, "buffer", None)
    if stream is not None:
        data = stream.read(limit + 1)
    else:
        data = sys.stdin.read(limit + 1).encode("utf-8", errors="replace")
    if len(data) > limit:
        raise TooLarge("stdin is larger than %d bytes" % limit,
                       data[:limit].decode("utf-8", "replace"))
    return data.decode("utf-8", errors="replace")


def read_text_capped(path, limit: int = FILE_MAX) -> str:
    """A small state file as text; TooLarge past `limit` bytes (the rest is never read)."""
    with open(str(path), "rb") as fh:
        data = fh.read(limit + 1)
    if len(data) > limit:
        raise TooLarge("%s is larger than %d bytes" % (Path(path).name, limit))
    return data.decode("utf-8", errors="replace")


def state_home() -> Path:
    """The per-user state directory ($XDG_STATE_HOME, else ~/.local/state)."""
    xdg = os.environ.get("XDG_STATE_HOME")
    return Path(xdg) if xdg else Path.home() / ".local" / "state"


def atomic_write_text(path, text: str) -> None:
    """Write `text` via a temp file + rename, so a reader never sees half a file."""
    path = Path(path)
    tmp = path.with_name("%s.%d.tmp" % (path.name, os.getpid()))
    try:
        with tmp.open("w", encoding="utf-8") as fh:
            fh.write(text)
        os.replace(str(tmp), str(path))
    finally:
        if tmp.exists():
            tmp.unlink()


def write_json(path, data: dict) -> None:
    """Write `data` as JSON via a temp file + rename, so a reader never sees half a file."""
    atomic_write_text(path, json.dumps(data))


def resolve_path(value, cwd):
    """Resolve an absolute path, or a relative path with a known base."""
    if value is None or (cwd is None and not os.path.isabs(value)):
        return None
    try:
        return (Path(cwd) / value if cwd else Path(value)).resolve()
    except (OSError, RuntimeError, ValueError):
        return None


def git_output(path, *args):
    return subprocess.run(["git", "-C", str(path), *args], capture_output=True, text=True,
                          check=True, timeout=2).stdout.rstrip("\n")


def git_worktree_root(path):
    """Return (checkout root, is primary worktree), or (None, False) outside Git."""
    try:
        out = git_output(path, "rev-parse", "--path-format=absolute", "--show-toplevel",
                         "--git-dir", "--git-common-dir").splitlines()
        top, git_dir, common = (Path(line).resolve() for line in out[:3])
        return top, git_dir == common
    except (OSError, ValueError, subprocess.SubprocessError):
        return None, False


def wrapper_options(arg, rest, with_value, *, cluster):
    """Yield wrapper options, removing separate option operands from the remaining words."""
    if cluster and arg.startswith("-") and not arg.startswith("--") and arg != "-":
        for i, char in enumerate(arg[1:], 2):
            option = "-" + char
            if option in with_value:
                yield option, arg[i:] or (rest.pop(0) if rest else "")
                return
            yield option, ""
    else:
        option, sep, value = arg.partition("=")
        if not sep and arg[:2] in ("-C", "-D") and len(arg) > 2 and not cluster:
            option, sep, value = arg[:2], "=", arg[2:]
        yield option, rest.pop(0) if not sep and option in with_value and rest else value
