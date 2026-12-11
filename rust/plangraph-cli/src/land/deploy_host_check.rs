//! Local file probes for the host install dry run.
use crate::deploy_manifest::{scan::systemd_words, UnitEntry};
use crate::host_sync::release::{
    artifacts_dir as release_artifacts_dir, binary_dir as release_binary_dir, cargo_path,
    executable as release_executable,
};
use crate::host_sync::{is_executable, resolve_on_path};
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

type Findings = BTreeSet<String>;
type Variables = BTreeMap<String, String>;

const MANAGER_KEYS: [&str; 5] = ["HOME", "USER", "LOGNAME", "SHELL", "PATH"];
const MANAGER_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

fn missing(out: &mut Findings, kind: &str, name: &str) {
    out.insert(format!(
        "MISSING {kind} {}",
        name.replace(char::is_whitespace, "%20")
    ));
}

fn missing_path(out: &mut Findings, kind: &str, path: &Path) {
    missing(out, kind, &path.to_string_lossy());
}

fn expand(value: &str, home: &Path) -> Option<String> {
    let mut out = String::new();
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch != '%' {
            out.push(ch);
            continue;
        }
        match chars.next()? {
            'h' => out.push_str(&home.to_string_lossy()),
            '%' => out.push('%'),
            _ => return None,
        }
    }
    if out == "~" {
        return Some(home.to_string_lossy().into_owned());
    }
    Some(match out.strip_prefix("~/") {
        Some(local) => home.join(local).to_string_lossy().into_owned(),
        None => out,
    })
}

fn read_regular_file(path: &Path) -> Option<String> {
    path.is_file()
        .then(|| fs::read_to_string(path).ok())
        .flatten()
}

fn env_vars(path: &Path) -> Option<Variables> {
    let text = read_regular_file(path)?;
    let mut vars = Variables::new();
    for line in logical_lines(&text) {
        let line = line.strip_prefix("export ").unwrap_or(&line);
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        let value = match value.as_bytes() {
            [b'"', .., b'"'] => {
                let mut chars = value[1..value.len() - 1].chars();
                let mut decoded = String::new();
                while let Some(ch) = chars.next() {
                    if ch == '\\' {
                        match chars.next() {
                            Some(c @ ('"' | '\\' | '$' | '`')) => decoded.push(c),
                            Some(c) => decoded.extend(['\\', c]),
                            None => decoded.push('\\'),
                        }
                    } else {
                        decoded.push(ch);
                    }
                }
                decoded
            }
            [b'\'', .., b'\''] => value[1..value.len() - 1].to_owned(),
            _ => value.to_owned(),
        };
        vars.insert(key.trim().to_owned(), value);
    }
    Some(vars)
}

fn logical_lines(text: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for raw in text.lines().map(str::trim) {
        if raw.starts_with(['#', ';']) {
            continue;
        }
        if let Some(continued) = raw.strip_suffix('\\') {
            line.push_str(continued);
            line.push(' ');
        } else {
            line.push_str(raw);
            lines.push(std::mem::take(&mut line));
        }
    }
    lines
}

#[derive(Default)]
struct Settings {
    env_declared: bool,
    env_files: Vec<String>,
    inline: Variables,
    workdir: Option<String>,
    commands: Vec<String>,
}

fn settings(text: &str) -> Settings {
    let mut found = Settings::default();
    for line in logical_lines(text) {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "EnvironmentFile" => {
                found.env_declared = true;
                if value.is_empty() {
                    found.env_files.clear();
                } else {
                    found.env_files.push(value.to_owned());
                }
            }
            "Environment" if value.is_empty() => found.inline.clear(),
            "Environment" => found
                .inline
                .extend(systemd_words(value).into_iter().filter_map(|word| {
                    word.split_once('=')
                        .map(|(key, value)| (key.to_owned(), value.to_owned()))
                })),
            "WorkingDirectory" => found.workdir = (!value.is_empty()).then(|| value.to_owned()),
            "ExecStart" if value.is_empty() => found.commands.clear(),
            "ExecStart" => found.commands.push(value.to_owned()),
            _ => {}
        }
    }
    found
}

fn fallback_vars(out: &mut Findings, entry: &UnitEntry, home: &Path) -> Variables {
    let config = home.join(".config/plangraph");
    let mut vars = Variables::new();
    for group in &entry.env_files {
        let found = group.split('|').find_map(|name| {
            let path = PathBuf::from(expand(name, home)?);
            env_vars(&config.join(path))
        });
        if let Some(found) = found {
            vars.extend(found);
        } else {
            missing(out, "env", group);
        }
    }
    vars
}

fn load_explicit(out: &mut Findings, vars: &mut Variables, raw: &str, home: &Path) {
    let (optional, name) = raw
        .strip_prefix('-')
        .map_or((false, raw), |path| (true, path));
    let path = expand(name, home).map(|path| home.join(path));
    match path.as_deref().and_then(env_vars) {
        Some(found) => vars.extend(found),
        None if !optional || path.as_ref().is_some_and(|path| path.exists()) => {
            if let Some(path) = path {
                missing_path(out, "file", &path);
            } else {
                missing(out, "file", name);
            }
        }
        None => {}
    }
}

fn is_path_value(key: &str, value: &str) -> bool {
    const SUFFIXES: [&str; 7] = [
        "_FILE",
        "_DIR",
        "_PATH",
        "_ROOT",
        "_PINS",
        "_WORKTREES",
        "_CONFIG",
    ];
    !value.contains("://")
        && (value.starts_with(['/', '~'])
            || SUFFIXES.iter().any(|suffix| key.ends_with(suffix))
            || value.starts_with("./")
            || value.starts_with("../"))
}

fn check_unit_settings(out: &mut Findings, found: Settings, fallback: &Variables, home: &Path) {
    let mut vars = found.inline;
    vars.extend(fallback.clone());
    for name in found.env_files {
        load_explicit(out, &mut vars, &name, home);
    }
    let mut start = home.to_path_buf();
    if let Some(dir) = found.workdir {
        let optional = dir.starts_with('-');
        let dir = dir.trim_start_matches('-');
        match expand(dir, home).map(|p| home.join(p)) {
            Some(path) if path.is_dir() => start = path,
            Some(path) if !optional => missing_path(out, "path", &path),
            None if !optional => missing(out, "path", dir),
            _ => {}
        }
    }
    for command in found.commands {
        check_command(out, &command, &vars, &start, home);
    }
}

fn check_command(out: &mut Findings, command: &str, vars: &Variables, start: &Path, home: &Path) {
    static BRACED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\$\{([A-Za-z_][A-Za-z0-9_]*)\}").unwrap());
    static BARE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\$([A-Za-z_][A-Za-z0-9_]*)$").unwrap());
    let words = systemd_words(command);
    let Some(raw) = words.first() else {
        return;
    };
    let program = raw.trim_start_matches(['@', '-', ':', '+', '!']);
    if !program.is_empty() {
        match expand(program, home) {
            Some(path) if path.contains('/') => {
                let path = Path::new(&path);
                if !path.is_absolute() || !is_executable(path) {
                    missing_path(out, "binary", path);
                }
            }
            Some(name) => {
                let manager = resolve_on_path(&name, Some(OsStr::new(MANAGER_PATH)));
                let configured = vars.get("PATH").and_then(|path| expand(path, home));
                if manager.is_none()
                    && resolve_on_path(&name, configured.as_deref().map(OsStr::new)).is_none()
                {
                    missing(out, "binary", &name);
                }
            }
            None => missing(out, "binary", program),
        }
    }
    if raw[..raw.len() - program.len()].contains(':') {
        return;
    }
    for word in &words[1..] {
        let word = word.replace("$$", "");
        for capture in BRACED.captures_iter(&word).chain(BARE.captures_iter(&word)) {
            let key = &capture[1];
            if MANAGER_KEYS.contains(&key) {
                continue;
            }
            match vars.get(key).filter(|v| !v.is_empty()) {
                None => missing(out, "env", key),
                Some(value) if is_path_value(key, value) => {
                    match expand(value, home).map(|p| start.join(p)) {
                        Some(path) if !path.exists() => missing_path(out, "path", &path),
                        None => missing(out, "path", key),
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }
}

pub(super) fn check_unit(repo: &Path, home: &Path, entry: &UnitEntry) -> Vec<String> {
    let mut findings = Findings::new();
    let mut units = Vec::new();
    for file in &entry.files {
        let relative = Path::new(&entry.source_dir()).join(file);
        match read_regular_file(&repo.join(&relative)) {
            Some(text) => units.push(settings(&text)),
            None => missing_path(&mut findings, "file", &relative),
        }
    }
    let inherited = if units.iter().any(|unit| unit.env_declared) {
        Variables::new()
    } else {
        fallback_vars(&mut findings, entry, home)
    };
    for unit in units {
        check_unit_settings(&mut findings, unit, &inherited, home);
    }
    findings.into_iter().collect()
}

pub(super) fn check_binary(repo: &Path, home: &Path, name: &str) -> Vec<String> {
    let mut findings = Findings::new();
    let path = std::env::var_os("PATH");
    if !is_executable(&cargo_path(home, path.as_deref())) {
        missing(&mut findings, "binary", "cargo");
    }
    if resolve_on_path("host-sync", path.as_deref()).is_none() {
        missing(&mut findings, "binary", "host-sync");
    }
    let executable = release_executable(name);
    match release_artifacts_dir(repo).map(|dir| dir.join(&executable)) {
        Ok(source) if !is_executable(&source) => missing_path(&mut findings, "binary", &source),
        Err(_) => missing(&mut findings, "env", "CARGO_TARGET_DIR"),
        _ => {}
    }
    let target = release_binary_dir(home);
    let destination = target.join(executable);
    if !target.is_dir() {
        missing_path(&mut findings, "path", &target);
    } else if fs::symlink_metadata(&destination).is_ok_and(|meta| meta.is_dir()) {
        missing_path(&mut findings, "path", &destination);
    }
    findings.into_iter().collect()
}
