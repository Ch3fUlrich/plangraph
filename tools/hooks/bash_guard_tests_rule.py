"""Opt-in test placement and Cargo target checks using local config and a 2 s git probe."""
import os
import re
import shlex
import tomllib
from pathlib import Path

from hook_common import git_worktree_root, read_text_capped, resolve_path, wrapper_options

TRAIN_MESSAGE = ("full-tree pytest is disabled on land/* and lane/* branches; "
                 "use python3 tools/affected_tests.py --run or supply an operator D-id "
                 "in PLANGRAPH_FULL_PYTEST_D_ID")
_PYTEST_VALUE_OPTIONS = frozenset((
    "-k", "-m", "-n", "-o", "-p", "-c", "--numprocesses", "--dist", "--override-ini",
    "--maxfail", "--tb", "--capture", "--basetemp", "--rootdir", "--confcutdir",
    "--ignore", "--ignore-glob", "--deselect", "--durations", "--durations-min",
    "--junitxml", "--junit-xml", "--log-file", "--log-level", "--color", "--import-mode",
))

MESSAGE = "bare test run on this host: use pgtest <command> (runs in agent-tests.slice)"
_PLACEMENT_WRAPPERS = frozenset(("sudo", "time", "xargs", "stdbuf", "ionice", "exec"))

# Only separate option operands need skipping; --option=value is one word.
_VALUE_OPTIONS = {
    "env": "-u --unset -C --chdir -S --split-string --argv0",
    "time": "-f --format -o --output",
    "nice": "-n --adjustment",
    "sudo": "-u --user -g --group -h --host -p --prompt -C --close-from "
            "-T --command-timeout -R --chroot -D --chdir -r --role -t --type",
    "timeout": "-s --signal -k --kill-after",
    "stdbuf": "-i --input -o --output -e --error",
    "exec": "-a",
    "ionice": "-c --class -n --classdata -p --pid -P --pgid -u --uid",
    "systemd-run": "--unit --description --slice -p --property --working-directory "
                   "--service-type --uid --gid --nice -E --setenv "
                   "--on-active --on-boot --on-startup --on-unit-active "
                   "--on-unit-inactive --on-calendar --on-clock-change "
                   "--on-timezone-change --timer-property --path-property "
                   "--socket-property -H --host -M --machine --job-mode",
    "xargs": "-a --arg-file -d --delimiter -E -I --replace -L --max-lines "
             "-n --max-args -P --max-procs -s --max-chars --process-slot-var",
}


def tests_required():
    """Unreadable or missing marker files do not opt a host in."""
    try:
        root = Path(os.environ.get("XDG_CONFIG_HOME") or Path.home() / ".config")
        with (root / "plangraph" / "pgtest-required").open("rb"):
            return True
    except (OSError, ValueError, RuntimeError):
        return False


def full_tree_pytest(args, checkout):
    """Look for a checkout-wide selector or pytest's implicit selection."""
    cwd, root = checkout
    suite = (root / "tests").resolve()
    narrowed, positional = False, False
    arguments = iter(args)
    for arg in arguments:
        if arg == "--" and not positional:
            positional = True
        elif not positional and arg.startswith("-"):
            if arg in _PYTEST_VALUE_OPTIONS:
                next(arguments, None)
        else:
            path = (cwd / arg.split("::", 1)[0]).resolve()
            if path == suite or path in suite.parents:
                return True
            narrowed |= path.is_relative_to(root) and path.exists()
    return not narrowed


def check_bare_tests(pos_words, wrapped_in_slice, *, placement_required=True,
                     checkout=None) -> str | None:
    """Inspect command positions, never arbitrary program arguments.

    Wrapper options with separate operands are skipped before inspecting the
    wrapped command. Import wrapper metadata lazily to avoid a module cycle.
    """
    from bash_guard_rules import _WRAPPERS, _ENV_ASSIGN_RE, _basename

    words = [w.text for w in pos_words]
    i = 0
    while i < len(words):
        word = words[i]
        name = _basename(word)
        if _ENV_ASSIGN_RE.match(word):
            i += 1
            continue
        if name in PGTEST_NAMES:
            if checkout is None:
                return None
            wrapped_in_slice = True
            i += 1
            continue
        if wrapped_in_slice and checkout is None:
            return None
        if name not in _WRAPPERS | _PLACEMENT_WRAPPERS:
            args = words[i + 1:]
            if name in ("pytest", "py.test"):
                if any(a in ("--version", "--collect-only", "-h", "--help") for a in args):
                    return None
                if checkout and full_tree_pytest(args, checkout):
                    return TRAIN_MESSAGE
                return MESSAGE if placement_required and not wrapped_in_slice else None
            if re.fullmatch(r"python(?:3(?:\.\d+)?)?", name):
                j = 0
                while j < len(args):
                    arg = args[j]
                    if arg == "-m":
                        return (check_bare_tests(pos_words[i + j + 2:], wrapped_in_slice,
                                                 placement_required=placement_required, checkout=checkout)
                                if args[j + 1:j + 2] in (["pytest"], ["py.test"]) else None)
                    if checkout and _basename(arg) == "pgtest.py":
                        return check_bare_tests(pos_words[i + j + 1:], wrapped_in_slice,
                                                placement_required=placement_required, checkout=checkout)
                    if arg in ("-c", "--") or not arg.startswith("-"):
                        break
                    j += 2 if arg in ("-W", "-X", "--check-hash-based-pycs") else 1
            if name == "cargo" and args and args[0].startswith("+"):
                args = args[1:]
            if placement_required and not wrapped_in_slice and name == "cargo" and args and args[0] in ("test", "nextest"):
                return MESSAGE
            return None
        wrapper = name
        i += 1
        while i < len(words):
            arg = words[i]
            if arg == "--":
                i += 1
                break
            if _ENV_ASSIGN_RE.match(arg):
                i += 1
                continue
            if not arg.startswith("-"):
                if wrapper == "timeout":
                    i += 1  # duration
                break
            if wrapper == "systemd-run" and (arg == "--slice=agent-tests.slice" or
                    (arg == "--slice" and words[i + 1:i + 2] == ["agent-tests.slice"])):
                wrapped_in_slice = True
            takes_value = arg in _VALUE_OPTIONS.get(wrapper, "").split()
            i += 2 if takes_value else 1
    return None


MAIN_TARGET_MESSAGE = ("bash-guard: DENIED - cargo %s would write its target to %s inside %s (a main checkout or "
                       ".claude/worktrees), outside every disk cap; set CARGO_TARGET_DIR to the shared target "
                       "(%s)")
PGTEST_NAMES = frozenset(("pgtest", "pgtest.py"))
_BUILDING = frozenset(("build", "b", "check", "c", "test", "t", "nextest", "clippy", "run", "r",
                       "bench", "doc", "d", "rustc", "llvm-cov"))
_CARGO_VALUE_OPTIONS = frozenset(("--color", "-Z", "--config", "-C"))
_CHDIR_OPTIONS = {"env": ("-C", "--chdir"), "sudo": ("-D", "--chdir"), "systemd-run": ("--working-directory",)}
_VAR_RE = re.compile(r"\$(?:([A-Za-z_]\w*)|\{([A-Za-z_]\w*)\})")


class ShellState:
    """Static shell directory and variables, with export attributes independent of values."""

    def __init__(self, cwd=None, inherited=None):
        self.cwd = Path(cwd) if cwd else None
        self.inherited = os.environ if inherited is None else inherited
        self.vars, self.exports = {}, {}

    def copy(self):
        other = ShellState(self.cwd, self.inherited)
        other.vars, other.exports = self.vars.copy(), self.exports.copy()
        return other

    def environment(self):
        env = dict(self.inherited)
        for name in self.vars.keys() | self.exports.keys():
            if not self.exports.get(name, name in self.inherited):
                env.pop(name, None)
            elif name in self.vars:
                env[name] = self.vars[name]
        return env

    def lookup(self, name):
        if name == "PWD":
            return str(self.cwd) if self.cwd else None
        return self.vars.get(name, self.inherited.get(name))

    def expand(self, text):
        """Resolve simple expansions; leave substitutions and unknown variables to the shell."""
        if "`" in text or "$" in _VAR_RE.sub("", text):
            return None
        values = {m.group(0): self.lookup(m.group(1) or m.group(2)) for m in _VAR_RE.finditer(text)}
        if None in values.values():
            return None
        text = _VAR_RE.sub(lambda m: values[m.group(0)], text)
        if text == "~" or text.startswith("~/"):
            home = self.lookup("HOME")
            return None if not home else home + text[1:]
        return text


def _assignment(word, state):
    name, _, raw = word.partition("=")
    value = state.expand(raw)
    if name.endswith("+"):
        name = name[:-1]
        previous = state.lookup(name)
        value = None if value is None else (previous or "") + value
    return name, value


def unwrap(words, state):
    """Return program, environment, directory, and any wrapper processes."""
    from bash_guard_rules import _WRAPPERS, _ENV_ASSIGN_RE, _basename

    env, cwd, words, wrapped = state.environment(), state.cwd, list(words), []
    while words:
        name = _basename(words[0])
        if _ENV_ASSIGN_RE.match(words[0]):
            key, value = _assignment(words.pop(0), state)
            env[key] = value
        elif name in PGTEST_NAMES:
            wrapped.append(words.pop(0))
        elif re.fullmatch(r"python(?:3(?:\.\d+)?)?", name):
            rest = words[1:]
            while rest and rest[0].startswith("-") and rest[0] not in ("-c", "-m", "--"):
                del rest[:2 if rest[0] in ("-W", "-X", "--check-hash-based-pycs") else 1]
            if not rest or _basename(rest[0]) not in PGTEST_NAMES:
                break
            wrapped.append(words[0])
            words = rest[1:]
        elif name in _WRAPPERS | _PLACEMENT_WRAPPERS:
            wrapped.append(words.pop(0))
            with_value = _VALUE_OPTIONS.get(name, "").split()
            while words:
                arg = words[0]
                if arg == "--":
                    words.pop(0)
                    break
                if not arg.startswith("-"):
                    if name == "timeout":
                        words.pop(0)  # duration
                    break
                words.pop(0)
                for option, value in wrapper_options(arg, words, with_value, cluster=name == "env"):
                    if name == "env" and option in ("-S", "--split-string"):
                        try:
                            words[:0] = shlex.split(value)
                        except ValueError:
                            return [], env, cwd, wrapped
                    elif option in _CHDIR_OPTIONS.get(name, ()):
                        cwd = resolve_path(state.expand(value), cwd)
                    elif name == "env" and option in ("-u", "--unset"):
                        env.pop(value, None)
                    elif name == "env" and option in ("-", "-i", "--ignore-environment"):
                        env.clear()
        else:
            break
    return words, env, cwd, wrapped


def uncapped_root(target):
    """The main checkout or .claude/worktrees tree `target` lies in; None elsewhere and in the shared target."""
    try:
        cache = Path(os.environ.get("XDG_CACHE_HOME") or Path.home() / ".cache") / "plangraph"
    except RuntimeError:
        cache = Path("/nonexistent")
    if target.is_relative_to(cache.resolve()):
        return None
    parts = target.parts
    for k in range(len(parts) - 1):
        if parts[k:k + 2] == (".claude", "worktrees"):
            return Path(*parts[:k + 2])
    probe = target
    while not probe.exists() and probe != probe.parent:
        probe = probe.parent
    top, main = git_worktree_root(probe if probe.is_dir() else probe.parent)
    return top if main else None


def _workspace_root(start):
    """Where cargo puts the default target: the enclosing [workspace] manifest, else the nearest manifest."""
    nearest = None
    for directory in (start, *start.parents):
        try:
            text = (directory / "Cargo.toml").read_text(errors="replace")
        except OSError:
            continue
        nearest = nearest or directory
        if re.search(r"^\s*\[workspace\b", text, re.M):
            return directory
    return nearest


def _cargo_options(args, options):
    """Yield requested options, respecting option operands and Cargo's argument separator."""
    arguments = iter(args)
    for arg in arguments:
        if arg == "--":
            break
        name, eq, value = arg.partition("=")
        if name in options:
            yield name, value if eq else next(arguments, None)


def _config_file_target(path):
    if path and path.is_file():
        try:
            return _config_value(tomllib.loads(read_text_capped(path)), path.parent.parent)
        except (OSError, ValueError):
            pass


def _config_value(config, base):
    build = (config or {}).get("build")
    value = build.get("target-dir") if isinstance(build, dict) else None
    return resolve_path(value, base) if isinstance(value, str) else None


def _cargo_config_target(configs, env, cwd):
    # CARGO_TARGET_DIR is a Cargo override outside the build.target-dir config hierarchy.
    if "CARGO_TARGET_DIR" in env:
        return resolve_path(env["CARGO_TARGET_DIR"] or None, cwd)
    for config in reversed(configs):
        if config is None:
            return None
        if "=" in config:
            try:
                target = _config_value(tomllib.loads(config), cwd)
            except tomllib.TOMLDecodeError:
                target = None
        else:
            target = _config_file_target(resolve_path(config, cwd))
        if target is not None:
            return target
    if "CARGO_BUILD_TARGET_DIR" in env:
        return resolve_path(env["CARGO_BUILD_TARGET_DIR"] or None, cwd)
    cargo_home = env.get("CARGO_HOME", "")
    if cargo_home:
        cargo_home = resolve_path(cargo_home, cwd)
    else:
        try:
            cargo_home = Path(env.get("HOME") or Path.home()) / ".cargo"
        except RuntimeError:
            cargo_home = None
    folders = [p / ".cargo" for p in (cwd, *cwd.parents)] if cwd else []
    if cargo_home:
        folders.append(cargo_home)
    for folder in folders:
        legacy = folder / "config"
        target = _config_file_target(legacy if legacy.is_file() else folder / "config.toml")
        if target is not None:
            return target
    return _DEFAULT_TARGET


_DEFAULT_TARGET = object()


def _cargo_target(args, state, env, cwd):
    """(Subcommand, target directory), applying Cargo flags, environment and config in priority order."""
    i = 0
    while i < len(args) and args[i].startswith(("+", "-")):
        flag, eq, value = args[i].partition("=")
        if flag.startswith("-C"):
            if flag != "-C":
                value = args[i][2:]
            elif not eq:
                value = args[i + 1] if i + 1 < len(args) else None
            cwd = resolve_path(state.expand(value) if value is not None else None, cwd)
        i += 2 if flag in _CARGO_VALUE_OPTIONS and not eq else 1
    sub = args[i] if i < len(args) else None
    if sub not in _BUILDING:
        return sub, None
    options = {}
    for name, value in _cargo_options(args[:i] + args[i + 1:],
                                      _CARGO_VALUE_OPTIONS | {"--target-dir", "--manifest-path"}):
        options.setdefault(name, []).append(state.expand(value) if value is not None else None)
    if "--target-dir" in options:
        return sub, resolve_path(options["--target-dir"][-1], cwd)
    target = _cargo_config_target(options.get("--config", []), env, cwd)
    if target is not _DEFAULT_TARGET:
        return sub, target
    start = cwd
    if "--manifest-path" in options:
        manifest = resolve_path(options["--manifest-path"][-1], cwd)
        start = manifest.parent if manifest else None
    root = _workspace_root(start) if start else None
    return sub, resolve_path("target", root)


def check_cargo_target(args, state, env, cwd):
    """Return a denial for a known Cargo target under a protected checkout."""
    sub, target = _cargo_target(args, state, env, cwd)
    root = uncapped_root(target) if target else None
    if root is not None:
        shared = os.environ.get("PLANGRAPH_CARGO_TARGET_DIR") or "~/.cache/plangraph/cargo-target"
        return MAIN_TARGET_MESSAGE % (sub, target, root, shared)
