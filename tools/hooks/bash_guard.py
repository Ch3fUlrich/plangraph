#!/usr/bin/env python3
"""Claude Code Bash PreToolUse hook.

Read one bounded JSON payload and deny unsafe command text with exit 2.
The shared scanner checks every command for the static rules. Cargo target
checks also follow the command's directory and environment through shell scopes.
"""
import json
import os
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from bash_guard_rules import (  # noqa: E402
    _DEPTH_MSG, _ENV_ASSIGN_RE, _MAX_C_DEPTH, _SHELLS, _basename, _shell_strings, check_command,
    declare_variables, train_checkout,
)
from bash_guard_rules2 import Word, scan  # noqa: E402
from bash_guard_tests_rule import (  # noqa: E402
    ShellState, _assignment, check_cargo_target, unwrap,
)
from hook_common import STDIN_MAX, TooLarge, read_stdin_text, resolve_path  # noqa: E402


_FLOW_PREFIXES = frozenset(("{", "if", "then", "elif", "else", "fi", "while",
                           "until", "do", "done", "!", "}", "coproc"))
_SEPARATORS = frozenset((";", "\n", "&", ";;", ";&", ";;&"))
_PIPE = frozenset(("|", "|&"))


def _tokens(flow):
    substitutions = []
    for token in flow:
        if isinstance(token, tuple) and token[0] == "substitution":
            substitutions.append(token)
            continue
        if isinstance(token, list):
            words = [w for w in token if not w.redir]
            while words and words[0].plain and words[0].text in _FLOW_PREFIXES:
                yield words.pop(0).text
            if words or substitutions:
                yield from substitutions
                yield words
        else:
            if substitutions:
                yield from substitutions
                yield []
            yield token
        substitutions.clear()


class _ShellFlow:
    """Group the scanner's command boundaries for Cargo's stateful check."""

    def __init__(self, flow):
        self.tokens = iter(_tokens(flow))
        self.token = next(self.tokens, None)

    def at(self, *values):
        return isinstance(self.token, str) and self.token in values

    def take(self):
        token = self.token
        self.token = next(self.tokens, None)
        return token

    def sequence(self, *ends):
        nodes = []
        while self.token is not None and not self.at(*ends):
            if self.at(*_SEPARATORS):
                self.take()
                continue
            chain = [(None, self.pipeline())]
            while self.at("&&", "||"):
                chain.append((self.take(), self.pipeline()))
            background = self.at("&")
            if self.at(*_SEPARATORS):
                self.take()
            nodes.append((background, chain))
        return nodes

    def pipeline(self):
        while self.at("\n"):
            self.take()
        invert = self.at("!")
        if invert:
            self.take()
        stages = [self.command()]
        while self.at(*_PIPE):
            self.take()
            while self.at("\n"):
                self.take()
            stages.append(self.command())
        return invert, stages

    def command(self):
        substitutions = []
        while isinstance(self.token, tuple) and self.token[0] == "substitution":
            substitutions.append(_ShellFlow(self.take()[1]).sequence())
        token = self.take()
        if isinstance(token, tuple):
            action = "subshell", _ShellFlow(token[1]).sequence()
        elif token == "{":
            body = self.sequence("}")
            if self.at("}"):
                self.take()
            action = "group", body
        elif token == "if":
            action = "if", self.branches()
        elif token in ("while", "until") or self.head(token) in ("for", "select"):
            condition = self.sequence("do")
            if self.at("do"):
                self.take()
            body = self.sequence("done")
            if self.at("done"):
                self.take()
            action = "loop", (token, condition, body)
        elif self.head(token) == "case":
            bodies = []
            while self.token is not None and not self.at("esac"):
                bodies.append(self.sequence("esac", ";;", ";&", ";;&"))
                if self.at(";;", ";&", ";;&"):
                    self.take()
            if self.at("esac"):
                self.take()
            action = "case", bodies
        elif token == "coproc":
            action = "subshell", [(False, [(None, (False, [self.command()]))])]
        else:
            action = "simple", token if isinstance(token, list) else []
        return substitutions, action

    @staticmethod
    def head(token):
        return token[0].text if isinstance(token, list) and token and token[0].plain else None

    def branches(self):
        branches = []
        while True:
            condition = self.sequence("then")
            if self.at("then"):
                self.take()
            branches.append((condition, self.sequence("elif", "else", "fi")))
            if not self.at("elif"):
                break
            self.take()
        if self.at("else"):
            self.take()
            otherwise = self.sequence("fi")
        else:
            otherwise = []
        if self.at("fi"):
            self.take()
        return branches, otherwise


class _CargoDenial(Exception):
    """A known target under the guard's existing checkout policy."""


def _distinct(outcomes):
    unique = {}
    for state, ok in outcomes:
        key = state.cwd, frozenset(state.vars.items()), frozenset(state.exports.items()), ok
        unique[key] = state, ok
    return list(unique.values())


def _statuses(state, ok):
    return [(state, True), (state, False)] if ok is None else [(state, ok)]


def _sequence(nodes, states, depth):
    outcomes = [(state, True) for state in states]
    for background, chain in nodes:
        inputs = _distinct((state, True if isinstance(ok, bool) else ok) for state, ok in outcomes)
        outcomes = inputs
        for operator, (invert, stages) in chain:
            following = []
            for state, ok in outcomes:
                if not isinstance(ok, bool) or (operator == "&&" and not ok) or (operator == "||" and ok):
                    following.append((state, ok))
                else:
                    following.extend(_pipeline(stages, invert, state, depth))
            outcomes = _distinct(following)
        if background:
            outcomes = inputs
    return outcomes


def _pipeline(stages, invert, state, depth):
    for stage in stages:
        result = _stage(stage, state, depth)
    if len(stages) > 1:
        result = [(state, ok if isinstance(ok, bool) else False) for _, ok in result]
    return [(out, ok != invert if isinstance(ok, bool) else ok) for out, ok in result]


def _stage(stage, state, depth):
    substitutions, (kind, action) = stage
    for body in substitutions:
        _sequence(body, [state], depth)
    if kind in ("group", "subshell"):
        outcomes = _sequence(action, [state], depth)
        return [(state, ok if isinstance(ok, bool) else False) for _, ok in outcomes] if kind == "subshell" else outcomes
    if kind == "if":
        branches, otherwise = action
        remaining, outcomes = [state], []
        for condition, body in branches:
            tested = _sequence(condition, remaining, depth)
            outcomes.extend(_sequence(body, [out for out, ok in tested if ok is True], depth))
            outcomes.extend((out, ok) for out, ok in tested if not isinstance(ok, bool))
            remaining = [out for out, ok in tested if ok is False]
        return outcomes + _sequence(otherwise, remaining, depth)
    if kind == "loop":
        return _loop(action, state, depth)
    if kind == "case":
        return [(state, True)] + [outcome for body in action
                                  for outcome in _sequence(body, [state], depth)]
    return _simple_cargo(action, state, depth)


def _loop(action, state, depth):
    token, condition, body = action
    remaining, observed, exits = [state], set(), []
    # Repeated abstract states converge. Further value-changing iterations are runtime-dependent.
    for _ in range(8):
        fresh = []
        for out in remaining:
            key = out.cwd, frozenset(out.vars.items()), frozenset(out.exports.items())
            if key not in observed:
                observed.add(key)
                fresh.append(out)
        if not fresh:
            break
        if token in ("while", "until"):
            tested = _sequence(condition, fresh, depth)
            exits.extend((out, True) for out, ok in tested if ok == "break" or ok is (token == "until"))
            fresh = [out for out, ok in tested if ok is (token == "while")]
        else:
            exits.extend((out, True) for out in fresh)
        finished = _sequence(body, fresh, depth)
        exits.extend((out, True) for out, ok in finished if ok == "break")
        remaining = [out for out, ok in finished if ok != "break"]
    return _distinct(exits)


def _nested_flow(text, state, depth):
    if depth >= _MAX_C_DEPTH:
        raise _CargoDenial(_DEPTH_MSG)
    flow = []
    scan(text, flow=flow)
    return _sequence(_ShellFlow(flow).sequence(), [state], depth + 1)


def _shell_effect(words, program, state, wrapped):
    """Apply a current-shell builtin and return its status when known."""
    if not program:
        if words and all(_ENV_ASSIGN_RE.match(w) for w in words):
            for word in words:
                key, value = _assignment(word, state)
                state.vars[key] = value
        return True
    if any(_basename(w) not in ("command", "builtin") for w in wrapped):
        return None
    name, args = _basename(program[0]), program[1:]
    if name in ("cd", "pushd"):
        operands = [a for a in args if a not in ("-P", "-L", "-e", "-@", "--")]
        if operands == ["-"]:
            state.cwd = None
            return None
        path = resolve_path(state.expand(operands[0] if operands else "~"), state.cwd)
        if path is not None and not path.is_dir():
            return False
        state.cwd = path
        return True if path is not None else None
    if name == "popd":
        state.cwd = None
    elif name in ("export", "declare", "typeset", "readonly"):
        declare_variables(name, args, state)
    elif name == "unset":
        for arg in (a for a in args if not a.startswith("-")):
            state.vars[arg] = None
            state.exports[arg] = False
    else:
        if name in ("true", ":", "false"):
            return name != "false"
        return None
    return True


def _simple_cargo(words, state, depth):
    text = [word.text for word in words]
    program, env, cwd, wrappers = unwrap(text, state)
    name = _basename(program[0]) if program else ""
    if name in ("break", "continue") and not wrappers and len(program) == 1:
        return [(state, name)]
    if name == "cargo":
        reason = check_cargo_target(program[1:], state, env, cwd)
        if reason:
            raise _CargoDenial(reason)
    elif name in _SHELLS:
        strings = _shell_strings([Word(arg) for arg in program], 1)
        for string in dict.fromkeys(strings):
            _nested_flow(string, ShellState(cwd, env), depth)
    elif name == "eval":
        nested = state.copy()
        nested.cwd = cwd
        parent_env = state.environment()
        for key, value in env.items():
            if parent_env.get(key) != value:
                nested.vars[key], nested.exports[key] = value, True
        outcomes = _nested_flow(" ".join(program[1:]), nested, depth)
        if not wrappers:
            for arg in text:
                if not _ENV_ASSIGN_RE.match(arg):
                    break
                key = arg.partition("=")[0].rstrip("+")
                for out, _ in outcomes:
                    for original, values in ((state.vars, out.vars), (state.exports, out.exports)):
                        if key in original:
                            values[key] = original[key]
                        else:
                            values.pop(key, None)
            return outcomes
    updated = state.copy()
    ok = _shell_effect(text, program, updated, wrappers)
    if ok is None and name in ("cd", "pushd") and updated.cwd is None:
        return [(updated, True), (state, False)]
    return _statuses(updated, ok)


def check_cargo_flow(flow, cwd):
    try:
        _sequence(_ShellFlow(flow).sequence(), [ShellState(cwd)], 0)
    except _CargoDenial as exc:
        return str(exc)
    return None


def main():
    strict = os.environ.get("PLANGRAPH_GUARD_FAIL_CLOSED") == "1"
    try:
        payload = json.loads(read_stdin_text())
    except TooLarge:
        sys.stderr.write("bash-guard: DENIED - hook input is larger than %d bytes; the guard fails closed.\n"
                         % STDIN_MAX)
        return 2
    except Exception as exc:
        if strict:
            return 1
        sys.stderr.write(
            "bash-guard: could not parse hook input as JSON, allowing (%s)\n" % exc)
        return 0
    if not isinstance(payload, dict):
        if strict:
            return 1
        sys.stderr.write("bash-guard: hook input is not a JSON object, allowing\n")
        return 0
    if payload.get("tool_name") != "Bash":
        return 0
    tool_input = payload.get("tool_input")
    if not isinstance(tool_input, dict):
        if strict:
            return 1
        sys.stderr.write("bash-guard: Bash tool_input missing or malformed, allowing\n")
        return 0
    command = tool_input.get("command")
    if not isinstance(command, str) or not command:
        return 1 if strict else 0
    try:
        cwd = payload.get("cwd")
        checkout = train_checkout(cwd if isinstance(cwd, str) else None)
        reason = check_command(command, checkout=checkout,
                               cwd=cwd if isinstance(cwd, str) and cwd else os.getcwd())
    except Exception as exc:  # check_command never raises; this is the last net
        if strict:
            return 1
        reason = ("bash-guard: DENIED - internal error while scanning the command "
                  "(%s); the guard fails closed." % type(exc).__name__)
    if reason:
        sys.stderr.write(reason + "\n")
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())
