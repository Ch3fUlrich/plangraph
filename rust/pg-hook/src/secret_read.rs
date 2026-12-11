//! Refuse to print a key, token or env file into a session's own output (PreToolUse guard).
//!
//! A fleet session runs with bypassed permissions, so nothing stops `cat ~/.config/plangraph/*`
//! from putting every secret of that directory into the transcript that goes to the model
//! provider. This guard reads the Bash command or the Read tool call, resolves each path
//! (tilde, `$HOME`, relative, `..`, globs against the file system) and refuses a printing verb
//! on a path under the credential list of `src/plangraph/config/secret_paths.json`. Checking a
//! file stays possible: `ls`, `stat`, `test -s` and `wc -c` are not printing verbs.
//!
//! It is a gate for one accident, not a sandbox: it reads the command text and does not model
//! variables other than the home and config-home ones, functions, or a script that opens the
//! file itself.
#[path = "secret_read_paths.rs"]
mod paths;
#[path = "secret_read_words.rs"]
mod words;

use paths::Context;
use serde_json::Value;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use words::{base, is_assignment, simple_commands};

/// Verbs that print the content of their file arguments.
const PRINT_VERBS: &[&str] = &[
    "cat", "tac", "head", "tail", "less", "more", "most", "nl", "od", "xxd", "hexdump", "strings",
    "base64", "sed", "awk", "gawk", "mawk", "bat", "jq", "yq", "cut", "sort", "uniq", "paste",
    "column", "fold", "diff", "cmp", "comm", "zcat", "source", ".", "grep", "egrep", "fgrep", "rg",
    "ag",
];
/// Verbs whose input redirect from a secret file prints nothing.
const QUIET_VERBS: &[&str] = &[
    "wc",
    "test",
    "[",
    "[[",
    "stat",
    "ls",
    "file",
    "sha256sum",
    "sha1sum",
    "md5sum",
    "cksum",
    "true",
    ":",
    "chmod",
    "chown",
];
/// Verbs that run their arguments as a command.
const WRAPPERS: &[&str] = &[
    "sudo", "env", "command", "builtin", "exec", "time", "nice", "nohup", "timeout", "xargs",
    "stdbuf", "setsid", "ionice",
];
const MAX_DEPTH: usize = 3;
/// An option taking a value consumes the rest of its cluster or the next word.
fn short_takes_value(verb: &str, flag: char) -> bool {
    let set = if verb.ends_with("grep") {
        "efmABCdD"
    } else {
        "efmABCgtTjMEr"
    };
    set.contains(flag)
}

/// Short flags that make the executable print only names or counts. They differ: grep's `-L`
/// lists files without a match, ripgrep's `-L` follows symlinks and still prints matches, and
/// ripgrep has no quiet flag outside `-l`, `-c` and `-q`.
fn quiet_short_flag(verb: &str, flag: char) -> bool {
    if verb.ends_with("grep") {
        matches!(flag, 'l' | 'L' | 'c' | 'q')
    } else if verb == "ag" {
        matches!(flag, 'l' | 'L' | 'c')
    } else {
        matches!(flag, 'l' | 'c' | 'q')
    }
}

const LONG_WITH_VALUE: &[&str] = &[
    "--regexp",
    "--file",
    "--max-count",
    "--after-context",
    "--before-context",
    "--context",
    "--binary-files",
    "--devices",
    "--directories",
    "--include",
    "--exclude",
    "--exclude-dir",
    "--exclude-from",
    "--label",
    "--glob",
    "--type",
    "--type-not",
    "--replace",
    "--threads",
];

/// A grep that prints no line: it lists names or counts. Option values (`-e PATTERN`, an attached
/// `-ePATTERN`, `--regexp=PATTERN`) are skipped, so a pattern never counts as a flag.
fn grep_is_quiet(verb: &str, args: &[String]) -> bool {
    let (mut quiet, mut index) = (false, 0);
    while index < args.len() {
        let arg = &args[index];
        index += 1;
        if arg == "--" {
            break;
        }
        if let Some(long) = arg.strip_prefix("--") {
            let name = format!("--{}", long.split('=').next().unwrap_or_default());
            if matches!(
                name.as_str(),
                "--files-with-matches"
                    | "--files-without-match"
                    | "--count"
                    | "--count-matches"
                    | "--quiet"
                    | "--silent"
            ) {
                quiet = true;
            } else if LONG_WITH_VALUE.contains(&name.as_str()) && !arg.contains('=') {
                index += 1;
            }
        } else if arg.len() > 1 && arg.starts_with('-') {
            let mut cluster = arg[1..].chars();
            while let Some(flag) = cluster.next() {
                if short_takes_value(verb, flag) {
                    if cluster.as_str().is_empty() {
                        index += 1;
                    }
                    break;
                }
                quiet |= quiet_short_flag(verb, flag);
            }
        }
    }
    quiet
}

/// Short options of a wrapper that take the next word as their value (`sudo -u root`).
fn wrapper_short_value(wrapper: &str, flag: char) -> bool {
    match wrapper {
        "sudo" => "ughpCDRTUrt".contains(flag),
        "env" => "uCS".contains(flag),
        "xargs" => "IJnPLsEdal".contains(flag),
        "timeout" => "sk".contains(flag),
        "nice" => flag == 'n',
        "ionice" => "cnp".contains(flag),
        "stdbuf" => "ioe".contains(flag),
        "time" => "fo".contains(flag),
        "exec" => flag == 'a',
        _ => false,
    }
}

/// Long options of a wrapper that take the next word as their value when written without `=`.
fn wrapper_long_value(wrapper: &str, name: &str) -> bool {
    matches!(
        (wrapper, name),
        (
            "sudo",
            "--user" | "--group" | "--host" | "--prompt" | "--chdir" | "--role" | "--type"
        ) | ("env", "--unset" | "--chdir" | "--split-string")
            | (
                "xargs",
                "--max-args"
                    | "--max-procs"
                    | "--max-lines"
                    | "--delimiter"
                    | "--arg-file"
                    | "--max-chars"
                    | "--eof"
            )
            | ("timeout", "--signal" | "--kill-after")
            | ("nice", "--adjustment")
            | ("time", "--format" | "--output")
    )
}

/// The index of the word after a wrapper's options, their values, assignments and, for
/// `timeout`, its duration.
fn skip_wrapper_options(words: &[String], mut at: usize, wrapper: &str) -> usize {
    while let Some(word) = words.get(at) {
        if let Some(long) = word.strip_prefix("--").filter(|l| !l.is_empty()) {
            at += 1;
            let name = format!("--{}", long.split('=').next().unwrap_or_default());
            if !long.contains('=') && wrapper_long_value(wrapper, &name) {
                at += 1;
            }
        } else if word.len() > 1 && word.starts_with('-') {
            at += 1;
            // The cluster's last flag takes the next word unless its value is attached.
            let mut cluster = word[1..].chars();
            while let Some(flag) = cluster.next() {
                if wrapper_short_value(wrapper, flag) {
                    if cluster.as_str().is_empty() {
                        at += 1;
                    }
                    break;
                }
            }
        } else if is_assignment(word)
            || (wrapper != "timeout" && word.chars().all(|c| c.is_ascii_digit()))
        {
            at += 1;
        } else {
            break;
        }
    }
    if wrapper == "timeout" && words.get(at).is_some() {
        at += 1;
    }
    at
}

/// Words that start a command without being it.
const RESERVED: &[&str] = &["if", "then", "do", "elif", "else", "while", "until", "!"];

/// The index of the verb: past assignments, redirections with their targets, reserved words and
/// wrappers with their options. A bare digits word is the descriptor of `2>&1`, whose operator
/// the splitter drops.
fn verb_index(words: &[String]) -> usize {
    let mut at = 0;
    while let Some(word) = words.get(at) {
        if is_assignment(word)
            || RESERVED.contains(&word.as_str())
            || word.chars().all(|c| c.is_ascii_digit())
        {
            at += 1;
        } else if word == ">" || word == "<" {
            at += 2;
        } else if let Some(wrapper) = Some(base(word)).filter(|w| WRAPPERS.contains(w)) {
            at = skip_wrapper_options(words, at + 1, wrapper);
        } else {
            break;
        }
    }
    at.min(words.len())
}

/// Candidate scripts of a shell's arguments, read as a shell reads them: a `c` anywhere in a
/// short-option cluster marks command mode, `-o`/`-O` and `--rcfile`/`--init-file` take the next
/// word, `-` or `--` end the options, and the script is the first operand. The word right after
/// the cluster with `c` is tried too, as dash-style shells take it (`sh -c -- 'cmd'`).
fn shell_scripts(args: &[String]) -> Vec<&str> {
    let (mut out, mut command_mode, mut at) = (Vec::new(), false, 0);
    while let Some(arg) = args.get(at) {
        if arg == "-" || arg == "--" {
            at += 1;
            break;
        }
        if arg.starts_with("--") {
            at += if matches!(arg.as_str(), "--rcfile" | "--init-file") {
                2
            } else {
                1
            };
        } else if arg.starts_with(['-', '+']) {
            let mut next = at + 1;
            for flag in arg[1..].chars() {
                if flag == 'c' {
                    command_mode = true;
                    out.extend(args.get(next).map(String::as_str));
                } else if matches!(flag, 'o' | 'O') {
                    next += 1;
                }
            }
            at = next;
        } else {
            break;
        }
    }
    if command_mode {
        out.extend(args.get(at).map(String::as_str));
    }
    out
}

fn refusal(verb: &str, file: &Path, ctx: &Context) -> String {
    let dir = ctx
        .deny
        .iter()
        .find(|denied| file.starts_with(denied))
        .map_or_else(|| file.to_path_buf(), Clone::clone);
    format!(
        "secret-read: refused: {verb} would print {} (under {}), which holds keys, tokens or env \
         files. Check a file with test -s FILE, stat FILE or wc -c FILE; list names with ls; \
         never print the directory.",
        file.display(),
        dir.display()
    )
}

/// The refusal for `command`, or `None` to allow.
pub fn check_command(command: &str, ctx: &Context) -> Option<String> {
    check_depth(command, ctx, 0)
}

fn check_depth(command: &str, ctx: &Context, depth: usize) -> Option<String> {
    let mut ctx = ctx.clone();
    let mut directories = Vec::new();
    for words in simple_commands(command) {
        match words.as_slice() {
            [marker] if marker == "(" => {
                directories.push(ctx.clone());
                continue;
            }
            [marker] if marker == ")" => {
                if let Some(previous) = directories.pop() {
                    ctx = previous;
                }
                continue;
            }
            _ => {}
        }
        let mut words = words.into_iter();
        let mut operands = Vec::new();
        while let Some(word) = words.next() {
            if word == ">" {
                words.next();
            } else {
                operands.push(word);
            }
        }
        let words = operands;
        let command_start = words
            .iter()
            .take_while(|w| is_assignment(w))
            .count();
        let at = verb_index(&words);
        // `< file` before the verb, as in `< file cat`, or alone as in `$(< file)`.
        for (index, word) in words[..at].iter().enumerate() {
            if word == "<" {
                if let Some(file) = words.get(index + 1).and_then(|t| ctx.secret_in(t)) {
                    return Some(refusal("redirect", &file, &ctx));
                }
            }
        }
        if words.first().is_some_and(|w| w == "<") {
            if let Some(file) = words.get(1).and_then(|t| ctx.secret_in(t)) {
                return Some(refusal("redirect", &file, &ctx));
            }
        }
        let Some(verb) = words.get(at).map(|w| base(w)) else {
            continue;
        };
        let args = &words[at + 1..];
        if depth < MAX_DEPTH && matches!(verb, "bash" | "sh" | "zsh" | "dash" | "ksh") {
            for script in shell_scripts(args) {
                if let Some(reason) = check_depth(script, &ctx, depth + 1) {
                    return Some(reason);
                }
            }
        }
        if depth < MAX_DEPTH && verb == "eval" {
            if let Some(reason) = check_depth(&args.join(" "), &ctx, depth + 1) {
                return Some(reason);
            }
        }
        let grep_family = verb.ends_with("grep") || matches!(verb, "rg" | "ag");
        let prints = if grep_family {
            !grep_is_quiet(verb, args)
        } else {
            PRINT_VERBS.contains(&verb)
        };
        let find_exec = verb == "find"
            && args
                .iter()
                .any(|a| matches!(a.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir"));
        for (index, word) in args.iter().enumerate() {
            let redirect = word == "<";
            let target = if redirect {
                args.get(index + 1)
            } else {
                Some(word)
            };
            let Some(target) = target else { continue };
            let reads = if redirect {
                !QUIET_VERBS.contains(&verb)
            } else {
                prints || find_exec
            };
            if reads {
                if let Some(file) = ctx.secret_in(target) {
                    return Some(refusal(verb, &file, &ctx));
                }
            }
        }
        if verb == "cd"
            && words[command_start..at]
                .iter()
                .all(|wrapper| {
                    matches!(wrapper.as_str(), "command" | "builtin" | "--")
                        || RESERVED.contains(&wrapper.as_str())
                })
        {
            ctx.chdir(args);
        }
    }
    None
}

/// The refusal for one tool call, or `None` to allow. `Read` and a `Grep` path print content;
/// `Glob` lists names and stays allowed.
pub fn check_tool(tool: &str, input: &Value, ctx: &Context) -> Option<String> {
    let key = match tool {
        "Bash" | "exec_command" => {
            let command = input["command"]
                .as_str()
                .or_else(|| input["cmd"].as_str())?;
            return check_command(command, ctx);
        }
        "Read" => "file_path",
        "Grep" => "path",
        _ => return None,
    };
    let path = input[key].as_str()?;
    ctx.secret_in(path).map(|file| refusal(tool, &file, ctx))
}

/// Entry of the `pg-hook secret-read` subcommand: PreToolUse payload on `input`, refusal text on
/// `diagnostic`, exit code 2 on a refusal and 0 otherwise (an unreadable payload is not a call).
pub fn hook(input: impl BufRead, diagnostic: &mut impl Write) -> i32 {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    let xdg = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
    match home {
        Some(home) => run_with(input, diagnostic, &home, xdg.as_deref()),
        None => 0,
    }
}

fn run_with(
    input: impl BufRead,
    diagnostic: &mut impl Write,
    home: &Path,
    xdg: Option<&Path>,
) -> i32 {
    let Ok(payload) = serde_json::from_reader::<_, Value>(input) else {
        return 0;
    };
    if payload["hook_event_name"] != "PreToolUse" {
        return 0;
    }
    let cwd = payload["cwd"]
        .as_str()
        .map_or_else(|| home.to_path_buf(), PathBuf::from);
    let ctx = Context::new(home, xdg, &cwd);
    let Some(tool) = payload["tool_name"].as_str() else {
        return 0;
    };
    match check_tool(tool, &payload["tool_input"], &ctx) {
        Some(reason) => {
            let _ = writeln!(diagnostic, "{reason}");
            2
        }
        None => 0,
    }
}

#[cfg(test)]
use serde_json::json;
#[cfg(test)]
#[path = "secret_read_tests.rs"]
mod tests;
