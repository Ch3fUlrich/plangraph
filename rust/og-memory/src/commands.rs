//! CLI for import, scheduled scan, the non-MCP legs and the scan switch.
//!
//! og-memory import --root DIR --actor A --mode offline|dry-run|write --manifest PATH
//!                  [--home H] [--project-map DIRNAME=SLUG]...
//! og-memory sync --actor A [--root DIR] [--state DIR] [--home H]
//! og-memory sync-enable|sync-disable|sync-status [--state DIR]
//! og-memory brief --project P [--max-bytes N]
//! og-memory submit --project P --file PATH
use crate::{
    claude_dir::{memory_dirs, memory_files},
    import::import_dir,
    io::{Memory, Transport},
    legs,
    manifest::{write_json_atomic, Manifest, ProjectReport},
    sync, Capabilities,
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

pub struct Env {
    pub home: String,
    pub state_home: Option<String>,
    pub now: fn() -> u64,
}
impl Env {
    pub fn from_process() -> Self {
        Self {
            home: std::env::var("HOME").unwrap_or_default(),
            state_home: std::env::var("XDG_STATE_HOME")
                .ok()
                .filter(|s| !s.is_empty()),
            now: || {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs())
            },
        }
    }
    fn default_state(&self) -> PathBuf {
        let base = self
            .state_home
            .clone()
            .unwrap_or_else(|| format!("{}/.local/state", self.home));
        Path::new(&base).join("og-memory")
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Output {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}
fn ok(stdout: String) -> Output {
    Output {
        code: 0,
        stdout,
        stderr: String::new(),
    }
}
fn fail(code: i32, stderr: impl Into<String>) -> Output {
    Output {
        code,
        stdout: String::new(),
        stderr: stderr.into(),
    }
}

type Flags = BTreeMap<String, Vec<String>>;
fn flags(args: &[String], allowed: &[&str], repeatable: &[&str]) -> Result<Flags, String> {
    let mut out = Flags::new();
    let (pairs, rest) = args.as_chunks::<2>();
    if !rest.is_empty() {
        return Err("MissingFlagValue".into());
    }
    for [key, value] in pairs {
        let name = key
            .strip_prefix("--")
            .filter(|k| allowed.contains(k))
            .ok_or("InvalidFlag")?;
        let values = out.entry(name.to_owned()).or_default();
        if !values.is_empty() && !repeatable.contains(&name) {
            return Err("DuplicateFlag".into());
        }
        values.push(value.clone());
    }
    Ok(out)
}
fn one<'a>(f: &'a Flags, key: &str) -> Option<&'a str> {
    f.get(key).and_then(|v| v.first()).map(String::as_str)
}
fn state_dir(f: &Flags, env: &Env) -> PathBuf {
    one(f, "state").map_or_else(|| env.default_state(), PathBuf::from)
}

/// Whether `args` names a command of this module and, if so, whether it needs
/// the configured transport. A disabled scan and an offline import need none.
pub fn wants_transport(args: &[String], env: &Env) -> Option<bool> {
    let rest = args.get(1..).unwrap_or_default();
    match args.first()?.as_str() {
        "import" => Some(
            flags(rest, IMPORT, &["project-map"])
                .ok()
                .and_then(|f| one(&f, "mode").map(|m| m != "offline"))
                .unwrap_or(false),
        ),
        "sync" => Some(flags(rest, SYNC, &[]).is_ok_and(|f| sync::enabled(&state_dir(&f, env)))),
        "brief" | "submit" => Some(true),
        "sync-enable" | "sync-disable" | "sync-status" => Some(false),
        _ => None,
    }
}
const IMPORT: &[&str] = &["root", "actor", "mode", "manifest", "home", "project-map"];
const SYNC: &[&str] = &["root", "state", "actor", "home"];

pub fn run<T: Transport>(
    m: Option<&mut Memory<T>>,
    caps: &Capabilities,
    args: &[String],
    env: &Env,
) -> Output {
    let rest = args.get(1..).unwrap_or_default();
    let result = match args.first().map(String::as_str) {
        Some("import") => import(m, caps, rest, env),
        Some("sync") => scan(m, caps, rest, env),
        Some(op @ ("sync-enable" | "sync-disable" | "sync-status")) => switch(op, rest, env),
        Some("brief") => brief(m, rest),
        Some("submit") => submit(m, caps, rest),
        _ => Err("InvalidOperation".into()),
    };
    result.unwrap_or_else(|reason| fail(1, reason))
}

fn import<T: Transport>(
    m: Option<&mut Memory<T>>,
    caps: &Capabilities,
    rest: &[String],
    env: &Env,
) -> Result<Output, String> {
    let f = flags(rest, IMPORT, &["project-map"])?;
    let (Some(root), Some(actor), Some(mode), Some(path)) = (
        one(&f, "root"),
        one(&f, "actor"),
        one(&f, "mode"),
        one(&f, "manifest"),
    ) else {
        return Err("MissingFlag".into());
    };
    let mode: &'static str = match mode {
        "offline" => "offline",
        "dry-run" => "dry-run",
        "write" => "write",
        _ => return Err("InvalidMode".into()),
    };
    let mut overrides = BTreeMap::new();
    for pair in f.get("project-map").into_iter().flatten() {
        let (dir, slug) = pair.split_once('=').ok_or("InvalidProjectMap")?;
        overrides.insert(dir.to_owned(), slug.to_owned());
    }
    let home = one(&f, "home").unwrap_or(&env.home);
    let dirs = memory_dirs(Path::new(root), home).map_err(|_| "RootUnreadable")?;
    let mut manifest = Manifest::new(mode, actor, (env.now)());
    let mut m = if mode == "offline" {
        None
    } else {
        Some(m.ok_or("HttpUnconfigured")?)
    };
    for mut dir in dirs {
        if let Some(slug) = overrides.get(&dir.dir_name) {
            dir.project = Some(slug.clone());
        }
        let (files, excluded) = memory_files(&dir.path).map_err(|_| "MemoryDirUnreadable")?;
        let memory = m.as_deref_mut();
        let entries = import_dir(memory, caps, &dir, actor, &files, mode == "dry-run");
        manifest.projects.push(ProjectReport {
            dir: dir.dir_name,
            project: dir.project,
            entries,
            excluded,
        });
    }
    manifest.finish((env.now)());
    write_json_atomic(Path::new(path), &manifest).map_err(|_| "ManifestUnwritable")?;
    Ok(Output {
        code: manifest.exit_code(),
        stdout: manifest.summary() + "\n",
        stderr: String::new(),
    })
}

fn scan<T: Transport>(
    m: Option<&mut Memory<T>>,
    caps: &Capabilities,
    rest: &[String],
    env: &Env,
) -> Result<Output, String> {
    let f = flags(rest, SYNC, &[])?;
    let cfg = sync::Config {
        root: one(&f, "root").map_or_else(
            || Path::new(&env.home).join(".claude/projects"),
            PathBuf::from,
        ),
        state: state_dir(&f, env),
        actor: one(&f, "actor").ok_or("MissingFlag")?.to_owned(),
        home: one(&f, "home").unwrap_or(&env.home).to_owned(),
    };
    if !sync::enabled(&cfg.state) {
        return Ok(ok("SyncDisabled\n".into()));
    }
    let m = m.ok_or("HttpUnconfigured")?;
    match sync::run(m, caps, &cfg, env.now).map_err(|_| "SyncStateUnavailable")? {
        sync::Outcome::Disabled => Ok(ok("SyncDisabled\n".into())),
        sync::Outcome::Busy => Ok(ok("SyncBusy\n".into())),
        sync::Outcome::Ran {
            manifest,
            lag_seconds,
        } => Ok(Output {
            code: manifest.exit_code(),
            stdout: format!("{} lag_s={lag_seconds}\n", manifest.summary()),
            stderr: String::new(),
        }),
    }
}

fn switch(op: &str, rest: &[String], env: &Env) -> Result<Output, String> {
    let state = state_dir(&flags(rest, &["state"], &[])?, env);
    match op {
        "sync-status" => {
            let status = std::fs::read_to_string(state.join("status.json"))
                .unwrap_or_else(|_| "{}\n".into());
            Ok(ok(format!("enabled={}\n{status}", sync::enabled(&state))))
        }
        _ => {
            let on = op == "sync-enable";
            sync::set_enabled(&state, on).map_err(|_| "SyncStateUnavailable")?;
            Ok(ok(format!(
                "{}\n",
                if on { "SyncEnabled" } else { "SyncDisabled" }
            )))
        }
    }
}

fn brief<T: Transport>(m: Option<&mut Memory<T>>, rest: &[String]) -> Result<Output, String> {
    let f = flags(rest, &["project", "max-bytes"], &[])?;
    let project = one(&f, "project").ok_or("MissingFlag")?;
    let max = match one(&f, "max-bytes") {
        None => legs::DEFAULT_MAX_BYTES,
        Some(v) => v.parse().map_err(|_| "InvalidFlag")?,
    };
    let m = m.ok_or("HttpUnconfigured")?;
    legs::brief(m, project, max)
        .map(ok)
        .map_err(|e| format!("{e:?}"))
}

fn submit<T: Transport>(
    m: Option<&mut Memory<T>>,
    caps: &Capabilities,
    rest: &[String],
) -> Result<Output, String> {
    let f = flags(rest, &["project", "file"], &[])?;
    let (Some(project), Some(file)) = (one(&f, "project"), one(&f, "file")) else {
        return Err("MissingFlag".into());
    };
    let text = std::fs::read(file).map_err(|_| "FileUnreadable")?;
    if text.len() > 1024 * 1024 {
        return Err("InputTooLarge".into());
    }
    let text = String::from_utf8(text).map_err(|_| "InvalidEnvelope")?;
    let m = m.ok_or("HttpUnconfigured")?;
    let report = legs::submit(m, caps, project, &text);
    let stdout = serde_json::to_string(&report).map_err(|_| "InvalidEnvelope")? + "\n";
    Ok(Output {
        code: report.exit_code(),
        stdout,
        stderr: String::new(),
    })
}

/// Retained-blocked memory files of one project from the scan state, for recall.
pub fn retained_files(project: &str, env: &Env) -> Vec<(String, String)> {
    sync::State::load(&env.default_state())
        .map(|s| s.retained(project))
        .unwrap_or_default()
}

#[cfg(test)]
#[path = "commands_tests.rs"]
mod tests;
