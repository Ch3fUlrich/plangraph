"""Sample provenance before package imports; never discover an enclosing repo."""
from functools import lru_cache
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys

CODE_TREE = Path(__file__).resolve().parents[2]


@lru_cache(maxsize=1)
def windows_tool_mounts():
    """Read Linux's drvfs and 9p mount points once, without probing those filesystems."""
    if sys.platform != 'linux':
        return ()
    try:
        mounts = Path('/proc/mounts').read_text(errors='surrogateescape')
    except OSError:
        return ()
    return tuple(Path(re.sub(r'\\([0-7]{3})', lambda m: chr(int(m[1], 8)), fields[1]))
                 for line in mounts.splitlines() if len(fields := line.split()) >= 3
                 and fields[2] in ('drvfs', '9p'))


def is_windows_tool_path(path):
    """Check mount membership without traversing its filesystem."""
    mounts = windows_tool_mounts()
    return bool(mounts) and any(Path(os.path.abspath(path)).is_relative_to(mount) for mount in mounts)


def linux_tool_path(path):
    """Keep PATH order while excluding paths lexically under Windows mounts."""
    if not windows_tool_mounts():
        return path
    return os.pathsep.join(entry for entry in path.split(os.pathsep)
                           if not is_windows_tool_path(entry))


def find_host_tool(name, *, path=None):
    """Resolve a host tool and explain when search skipped Windows mount entries."""
    raw = os.environ.get('PATH', os.defpath) if path is None else path
    filtered = linux_tool_path(raw)
    if os.path.dirname(name) and is_windows_tool_path(name):
        return None, 'not on Linux PATH (drvfs/9p entries excluded)'
    binary = shutil.which(name, path=filtered)
    reason = 'not on PATH' if raw == filtered else 'not on Linux PATH (drvfs/9p entries excluded)'
    return binary, None if binary else reason


def repo_git(repo, *args, check=True):
    """Read the explicitly named repository through the host's Linux tool path."""
    env = {key: value for key, value in os.environ.items() if not key.startswith('GIT_')}
    env['GIT_TERMINAL_PROMPT'] = '0'
    env['PATH'] = linux_tool_path(env.get('PATH', os.defpath))
    return subprocess.run(['git', '-C', str(repo), *args], check=check, capture_output=True,
                          text=True, timeout=30, env=env)


def code_identity(repo):
    try:
        if Path(repo_git(repo, 'rev-parse', '--show-toplevel').stdout.strip()).resolve() != repo.resolve():
            return None, None, None
        sha = repo_git(repo, 'rev-parse', '--verify', 'HEAD^{commit}').stdout.strip()
        branch = repo_git(repo, 'symbolic-ref', '--short', '-q', 'HEAD', check=False).stdout.strip() or None
        flags = repo_git(repo, 'ls-files', '-v').stdout.splitlines()
        dirty = (bool(repo_git(repo, 'status', '--porcelain', '--untracked-files=no').stdout)
                 or any(line[0] != 'H' for line in flags))
        return None if dirty else sha, branch, dirty
    except (OSError, subprocess.SubprocessError):
        return None, None, None


LOADED_IDENTITY = code_identity(CODE_TREE)
