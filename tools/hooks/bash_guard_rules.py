"""Static Bash deny rules and the checks that share the shell scanner.

Check every lexed command, including nested commands and wrapper operands.
Malformed, oversized, or excessively nested commands fail closed.
"""
import os
import re
import sys
from subprocess import SubprocessError
from pathlib import Path

from bash_guard_rules2 import lead, scan
from bash_guard_tests_rule import PGTEST_NAMES, _assignment, check_bare_tests, tests_required
from hook_common import git_output

MAX_COMMAND_BYTES = 1024 * 1024  # 1 MiB
_MAX_C_DEPTH = 3  # `shell -c` / `eval` strings nested inside each other

_ENV_ASSIGN_RE = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*\+?=")
_CLAUDE_BG_FLAGS = ("--bg", "--background")
_CLAUDE_BG_OR_PRINT_FLAGS = (*_CLAUDE_BG_FLAGS, "-p", "--print")
# UUID or 8..64 hex char short session id accepted by `claude --bg --resume`.
_RESUME_ID_RE = re.compile(
    r"^(?:[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}|[0-9a-fA-F]{8,64})$"
)
# The argument to `-m` consumes the remainder of its short-option cluster.
_CLAUDE_SHORT_FLAGS_WITH_ARG = ("m",)
_SHELLS = frozenset(("bash", "sh", "zsh", "dash", "ksh", "ash", "mksh", "rbash"))
# bash long options that take an argument (the others take none).
_SHELL_LONG_FLAGS_WITH_ARG = ("--rcfile", "--init-file")
_CARGO_FLOW_NAMES = _SHELLS | {"cargo", "env", "eval"}
_WRAPPERS = frozenset((
    "env", "time", "nice", "nohup", "sudo", "timeout", "stdbuf", "setsid",
    "command", "builtin", "exec", "ionice", "systemd-run", "xargs",
)) | PGTEST_NAMES

_HEREDOC_MSG = (
    "bash-guard: DENIED - unquoted heredoc <<%s whose body contains a "
    "backtick or $(...) command substitution; the shell expands that "
    "before the command even runs (the netplan-apply incident shape). "
    "Quote the delimiter if this is prose, not a command: <<'%s'.")
_CLAUDE_MSG = (
    "bash-guard: DENIED - claude %s carries %s argument "
    "containing a backtick or $(...) command substitution; the CALLING "
    "shell expands that before claude ever sees the prompt. Use single "
    "quotes, or pass the prompt from a file, instead.")
_CLAUDE_BG_LAUNCHER_MSG = (
    "bash-guard: DENIED - sessions are launched only by the fleet launcher "
    "(spawner session_launch / fleet-launch), which allocates the name counter; "
    "send the launch request to routing (D-158).")
_PGREP_WAIT_MSG = (
    "bash-guard: DENIED - pgrep -f can match the wait loop's own command line. "
    "Wait on the PID or unit, or run the original command with run_in_background=true.")
_POLL_LOOP_MSG = (
    "bash-guard: DENIED - a while/until/for loop that polls gh or ssh with sleep hangs on one "
    "stuck call and is lost with the session. Wait with `plangraph wait ci --pr N` (or "
    "`plangraph wait files --status FILE`), which has a deadline and writes its result file.")
_DEPTH_MSG = (
    "bash-guard: DENIED - shell -c / eval strings nested more than %d levels "
    "deep; the guard cannot scan that far and fails closed. Flatten the "
    "command or run a script file." % _MAX_C_DEPTH)
_SIZE_MSG = (
    "bash-guard: DENIED - command is larger than the 1 MiB scan limit; the "
    "guard fails closed. Pass the text from a file.")
_PARSE_MSG = (
    "bash-guard: DENIED - could not parse this command (%s); the guard fails "
    "closed. Simplify the quoting or pass the text from a file.")
def _has_unescaped_heredoc_injection(text):
    """Scan an unquoted heredoc body character by character.
    A backslash escapes the next character, so \\` and \\$( are literal.
    Two backslashes (an escaped backslash) followed by a backtick or $(
    leaves the trigger live and is denied."""
    i, n = 0, len(text)
    while i < n:
        c = text[i]
        if c == "\\" and i + 1 < n:
            i += 2
            continue
        if c == "`" or (c == "$" and text.startswith("(", i + 1)):
            return True
        i += 1
    return False


# ─── claude --bg / -p / --print scanner ────────────────────────────────

def _basename(token):
    return token.replace("\\", "/").rsplit("/", 1)[-1]


def _is_short_cluster_with(word, target):
    """True if word is a single-dash alphabetic short-flag cluster carrying
    `target` before any flag in `_CLAUDE_SHORT_FLAGS_WITH_ARG` swallows the rest."""
    if not word.startswith("-") or word.startswith("--"):
        return False
    cluster = word[1:]
    if not cluster or not cluster.isascii() or not cluster.isalpha():
        return False
    for ch in cluster:
        if ch in _CLAUDE_SHORT_FLAGS_WITH_ARG:
            return False
        if ch == target:
            return True
    return False


def _is_short_p_cluster(word):
    """True if word is a single-dash short-flag cluster that carries a
    literal ``-p`` once expanded getopt(3)-style (``-pq`` is ``-p -q``).

    Cluster letters are read left to right. A letter from
    ``_CLAUDE_SHORT_FLAGS_WITH_ARG`` takes an option-argument and
    swallows the rest of the cluster, so ``-mp`` is ``-m p`` (model gets
    the value "p") and carries no ``-p``. A letter that is not a known
    claude short flag is treated as value-less: ``-pz`` still carries
    ``-p`` (over-deny on an unknown flag is harmless), and ``-print`` is
    ``-p -r -i -n -t``, carrying ``-p`` as its first flag."""
    return _is_short_cluster_with(word, "p")


def _is_name_flag(word):
    """True if word sets claude's session name (`-n`, `--name`, `--name=...`,
    `-n<val>`, or a short-flag cluster carrying `n`)."""
    flag_part = word.partition("=")[0]
    if flag_part in ("-n", "--name"):
        return True
    if word.startswith("-n") and not word.startswith("--"):
        return True
    return _is_short_cluster_with(flag_part, "n")


def _extract_flag_hit(word):
    """If word is or contains a claude background/print flag, return the
    canonical flag name, else None."""
    flag_part = word.partition("=")[0]
    if flag_part in _CLAUDE_BG_OR_PRINT_FLAGS:
        return flag_part
    if _is_short_p_cluster(flag_part):
        return "-p"
    return None


def _suffix(pos, extra):
    """For each index k: the first claude background/print flag at or after
    it, and the live bits of every word at or after it (`extra` carries the
    redirection targets, which can hold a prompt too: `claude -p <<< "$(x)"`)."""
    n = len(pos)
    flags, live = [None] * (n + 1), [extra] * (n + 1)
    for k in range(n - 1, -1, -1):
        flags[k] = _extract_flag_hit(pos[k].text) or flags[k + 1]
        live[k] = live[k + 1] | pos[k].live
    return flags, live


def _has_bg_flag(words):
    """True if any word carries a claude background flag (`--bg` or
    `--background`, bare or `=<value>`). Any `=...` value (including
    `--bg=0` / `--background=0`) is denied (fail closed)."""
    return any(_extract_flag_hit(w.text) in _CLAUDE_BG_FLAGS for w in words)


def _has_resume_arg(words):
    """True if words include `--resume <id>`, `--resume=<id>`, `-r <id>`, or
    `-r=<id>` with a UUID/hex id, no malformed `--resume`/`-r`, and no `-n`/`--name`."""
    found = False
    i = 0
    n = len(words)
    while i < n:
        text = words[i].text
        if _is_name_flag(text):
            return False
        if text in ("--resume", "-r"):
            if i + 1 >= n or not _RESUME_ID_RE.fullmatch(words[i + 1].text):
                return False
            found = True
            i += 2
            continue
        if text.startswith(("--resume=", "-r=")):
            if not _RESUME_ID_RE.fullmatch(text.partition("=")[2]):
                return False
            found = True
        i += 1
    return found


def _shell_strings(words, k):
    """Candidate command strings of the shell whose arguments start at
    words[k]. Options are read the way bash reads them: cluster letters left
    to right, each `o`/`O` takes the next word, `c` marks command mode, and
    `-`, `--` or the first operand ends the options. The command string is
    the first operand; the word right after the cluster that carries `c` is
    tried too (dash-style shells take that one), so `bash -ce '...'`,
    `bash -c -e '...'`, `bash -O extglob -c '...'` and `sh -c -- '...'` are
    all read."""
    n, out, c_seen = len(words), [], False
    while k < n:
        arg = words[k].text
        if arg in ("-", "--"):
            k += 1
            break
        if arg.startswith("--"):
            k += 2 if arg in _SHELL_LONG_FLAGS_WITH_ARG else 1
        elif arg[:1] in ("-", "+"):
            nxt = k + 1
            for letter in arg[1:]:
                if letter == "c":
                    c_seen = True
                    if nxt < n:
                        out.append(words[nxt].text)
                elif letter in "oO":
                    nxt += 1
            k = nxt
        else:
            break
    if c_seen and k < n:
        out.append(words[k].text)
    return out


def _pgrep_matches_parent(args, command):
    """A literal full-command pattern also matches the shell carrying it."""
    full = False
    for word in args[:-1]:
        flag = word.text
        if flag == "--":
            break
        if flag == "--full":
            full = True
        elif re.fullmatch(r"-[afcilnoqw]+", flag):
            full |= "f" in flag
        else:
            return False
    if not full or not args:
        return False
    pattern = args[-1].text
    return bool(pattern) and pattern in command and not args[-1].live and not re.search(r"[\\^$*+?{}\[\]()|]", pattern)


_LOOP_WORDS = ("while", "until", "for")
_POLLED = ("gh", "ssh")


def _polls_with_sleep(commands):
    """A loop whose commands include `sleep` and a `gh` or `ssh` call (the hand wait of LE-HAND-CI-WAIT-HUNG)."""
    looped, names = False, set()
    for cmd in commands:
        pos = [w for w in cmd if not w.redir]
        i = lead(pos)
        looped |= any(w.plain and w.text in _LOOP_WORDS for w in pos[:i + 1])
        while i < len(pos) and _ENV_ASSIGN_RE.match(pos[i].text):
            i += 1
        if i >= len(pos):
            continue
        # Only the executable counts (and what a wrapper runs): `echo gh` and `grep ssh f` poll nothing.
        head = _basename(pos[i].text)
        names.add(head)
        if head in _WRAPPERS:
            names.update(_basename(w.text) for w in pos[i + 1:])
    return looped and "sleep" in names and bool(names & set(_POLLED))


def _retired_model_reason(args):
    for i, word in enumerate(args):
        option = word.text
        if option == "--":
            break
        if option in ("-m", "--model"):
            model = args[i + 1].text if i + 1 < len(args) else ""
        elif option.startswith("--model="):
            model = option.removeprefix("--model=")
        elif option.startswith("-m"):
            model = option[2:].removeprefix("=")
        else:
            continue
        # Use the guard's own checkout so the command cannot select the policy.
        sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "src"))
        try:
            from plangraph.retired_models import RetiredModelError, check_retired
            try:
                check_retired(model)
            except RetiredModelError as exc:
                return f"bash-guard: DENIED - {exc}"
        finally:
            sys.path.pop(0)


def train_checkout(cwd):
    """Resolve the train branch and root of the worktree the tool will use."""
    if re.fullmatch(r"D-[0-9]+", os.environ.get("PLANGRAPH_FULL_PYTEST_D_ID", "")):
        return None
    try:
        cwd = Path(cwd or Path.cwd()).resolve()

        branch = git_output(cwd, "symbolic-ref", "--quiet", "--short", "HEAD")
        if branch.startswith(("land/", "lane/")):
            return cwd, Path(git_output(cwd, "rev-parse", "--show-toplevel"))
    except (OSError, ValueError, SubprocessError):
        pass
    return None


def declare_variables(name, args, state):
    exported = True if name == "export" else None
    for arg in args:
        if arg.startswith(("-", "+")):
            if name == "export" and arg.startswith("-") and "n" in arg:
                exported = False
            if name != "export" and "x" in arg:
                exported = arg.startswith("-")
            continue
        key = arg
        if "=" in arg:
            key, value = _assignment(arg, state)
            state.vars[key] = value
        if exported is not None:
            state.exports[key] = exported


def _check_simple(cmd, depth, placement_required, pending_loop, command, checkout):
    pos = [w for w in cmd if not w.redir]
    i = lead(pos)
    loop_condition = pending_loop or any(w.text in ("while", "until") for w in pos[:i])
    while i < len(pos) and _ENV_ASSIGN_RE.match(pos[i].text):
        i += 1
    if i >= len(pos):
        return None
    if placement_required or checkout:
        reason = check_bare_tests(pos[i:], False, placement_required=placement_required, checkout=checkout)
        if reason:
            return reason
    wrapped = _basename(pos[i].text) in _WRAPPERS
    sfx, evaled = None, False
    for j in (range(i, len(pos)) if wrapped else (i,)):
        word = pos[j]
        name = _basename(word.text)
        if loop_condition and name == "pgrep" and _pgrep_matches_parent(pos[j + 1:], command):
            return _PGREP_WAIT_MSG
        if name in ("codex", "codex.exe", "opencode", "opencode.exe"):
            reason = _retired_model_reason(pos[j + 1:])
            if reason:
                return reason
        if name in ("claude", "claude.exe") or (
                word.live and "claude" in word.text and not _ENV_ASSIGN_RE.match(word.text)):
            if sfx is None:
                sfx = _suffix(pos, max([w.live for w in cmd if w.redir], default=0))
            flag, live = sfx[0][j + 1], sfx[1][j + 1]
            if flag and live:
                return _CLAUDE_MSG % (flag, "a double-quoted" if live & 1 else "an unquoted")
            if _has_bg_flag(pos[j + 1:]) and not _has_resume_arg(pos[j + 1:]):
                return _CLAUDE_BG_LAUNCHER_MSG
        elif name in _SHELLS:
            for string in _shell_strings(pos, j + 1):
                reason = check_command(string, depth + 1, placement_required, checkout=checkout)
                if reason:
                    return reason
        elif name == "eval" and not evaled:
            evaled = True
            reason = check_command(" ".join(w.text for w in pos[j + 1:]), depth + 1, placement_required,
                                    checkout=checkout)
            if reason:
                return reason
    return None


def check_command(command, depth=0, placement_required=None, *, checkout=None, cwd=None):
    """The deny message for `command`, or None to allow. Never raises: a
    command that cannot be scanned is denied (fail closed)."""
    if depth > _MAX_C_DEPTH:
        return _DEPTH_MSG
    if len(command.encode("utf-8", "surrogatepass")) > MAX_COMMAND_BYTES:
        return _SIZE_MSG
    try:
        if placement_required is None:
            placement_required = tests_required()
        flow = [] if depth == 0 else None
        commands, heredocs = scan(command, flow=flow)
        for delim, quoted, body in heredocs:
            if not quoted and _has_unescaped_heredoc_injection(body):
                return _HEREDOC_MSG % (delim, delim)
        if _polls_with_sleep(commands):
            return _POLL_LOOP_MSG
        pending_loop = False
        for cmd in commands:
            reason = _check_simple(cmd, depth, placement_required, pending_loop, command, checkout)
            if reason:
                return reason
            pending_loop = (cmd[-1].plain and cmd[-1].text in ("while", "until")
                            and lead(cmd) == len(cmd))
        if flow and any(_basename(w.text) in _CARGO_FLOW_NAMES for c in commands for w in c):
            from bash_guard import check_cargo_flow
            return check_cargo_flow(flow, cwd)
    except Exception as exc:  # ParseError, RecursionError, MemoryError, a bug: all fail closed
        return _PARSE_MSG % (str(exc) or type(exc).__name__)[:80]
    return None
