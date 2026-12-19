//! Product commands that replace per-host site scripts, all reading the one site config
//! (`config`): `host-run`, `keeper --as`, `resume-digest --role` and `doctor site`.
//! Every run appends one JSON line to `<state>/site-commands.jsonl` (command, outcome,
//! counts; never config values or arguments).
pub mod check;
pub mod config;
pub mod host_profile;
pub mod host_run;
pub mod keeper_as;
pub mod resume;
pub mod resume_git;

use config::{expand, SiteConfig};
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

const LOG: &str = "site-commands.jsonl";

pub fn record(home: &Path, mut row: Value) {
    let state = crate::paths::state(home);
    row["ts"] = json!(chrono::Utc::now().to_rfc3339());
    let _ = std::fs::create_dir_all(&state);
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(state.join(LOG))
    {
        let _ = writeln!(f, "{row}");
    }
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

/// Observe a kit replacement whose CLI returns its final process exit code.
pub fn observe_command(command: &str, run: impl FnOnce() -> i32) -> i32 {
    let started = Instant::now();
    let exit = run();
    if let Some(home) = home() {
        record_outcome(
            &home,
            json!({"command": command, "exit": exit,
            "duration_ms": started.elapsed().as_millis() as u64}),
        );
    }
    exit
}

/// Record the exit and notify routing with the fields safe to share across hosts.
fn record_outcome(home: &Path, row: Value) {
    let failure = row["exit"].as_i64().filter(|&exit| exit != 0);
    if let (Some(command), Some(exit)) = (row["command"].as_str(), failure) {
        let local_host = std::env::var("HOST_LINK_ID")
            .ok()
            .filter(|host| pg_worker_core::fleet_series::valid_host(host));
        let host = row["host"]
            .as_str()
            .or(local_host.as_deref())
            .unwrap_or("local");
        if let Err(error) = pg_worker_core::host_link::enqueue_site_command_failure(
            &crate::paths::state(home),
            command,
            host,
            row["head"].as_str(),
            exit,
        ) {
            eprintln!(
                "{command}: could not queue routing alert ({})",
                error.kind()
            );
        }
    }
    record(home, row);
}

/// Some(exit code) when `args` is one of this module's commands.
pub fn cli(args: &[String]) -> Option<i32> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    if let ["host-run", "--build-step", limit, script] = words.as_slice() {
        return Some(host_run::build_step(limit, script).unwrap_or_else(|error| {
            eprintln!("host-run: {error}");
            2
        }));
    }
    let command = match words.as_slice() {
        ["host-run", ..] => "host-run",
        ["host-profile", ..] => "host-profile",
        ["doctor", "site", ..] => "doctor-site",
        ["keeper", "--as", ..] => "keeper-as",
        ["resume-digest", flag, ..] if flag.starts_with("--") => "resume-digest",
        _ => return None,
    };
    if command == "host-run" && codex_sandbox() {
        eprintln!(
            "host-run: inside the Codex sandbox. Use the orchestrator or a worker-placed run."
        );
        return Some(2);
    }
    let Some(home) = home() else {
        eprintln!("{command}: home unavailable");
        return Some(2);
    };
    let cfg = match SiteConfig::load(&home) {
        Ok(cfg) => cfg,
        Err(e) => {
            eprintln!("{command}: {e}");
            if command == "host-run" {
                record_outcome(
                    &home,
                    json!({"command": command, "exit": 2, "phase": "configuration"}),
                );
            }
            return Some(2);
        }
    };
    let result = match command {
        "host-run" => host_run_cli(&home, &cfg, &args[1..]),
        "host-profile" => host_profile::run(&home, &cfg, &args[1..]),
        "doctor-site" => doctor_cli(&home, &cfg, &args[2..]),
        "keeper-as" => keeper_cli(&home, &cfg, &args[2..]),
        _ => resume_cli(&home, &cfg, &args[1..]),
    };
    Some(result.unwrap_or_else(|e| {
        eprintln!("{command}: {e}");
        if command == "host-run" {
            record_outcome(&home, json!({"command": command, "exit": 2}));
        } else {
            record(&home, json!({"command": command, "exit": 2, "error": e}));
        }
        2
    }))
}

/// Detect the Codex sandbox before host-run reads configuration or starts SSH.
fn codex_sandbox() -> bool {
    if std::env::var_os("CODEX_SANDBOX").is_some_and(|mode| !mode.is_empty()) {
        return true;
    }
    let codex = std::env::var_os("CODEX_THREAD_ID").is_some()
        || std::env::var_os("CODEX_SESSION_ID").is_some();
    // Codex's workspace-write user namespace remaps the parent UID, including root.
    cfg!(target_os = "linux")
        && codex
        && std::fs::read_to_string("/proc/self/uid_map").is_ok_and(|map| {
            !map.lines().any(|line| {
                let mut columns = line.split_whitespace();
                columns.next() == Some("0") && columns.next() == Some("0")
            })
        })
}

/// Execute an admitted host-run request and record its outcome.
fn host_run_cli(home: &Path, cfg: &SiteConfig, args: &[String]) -> Result<i32, String> {
    let started = Instant::now();
    let req = host_run::parse(args)?;
    let out = host_run::run(home, cfg, &req)?;
    record_outcome(
        home,
        json!({"command": "host-run", "host": out.host, "head": out.head,
               "bundled": out.bundled, "commands": req.commands.len(), "exit": out.exit,
               "duration_ms": started.elapsed().as_millis() as u64}),
    );
    Ok(out.exit)
}

fn doctor_cli(home: &Path, cfg: &SiteConfig, args: &[String]) -> Result<i32, String> {
    let limit = match args {
        [] => 50,
        [flag, n] if flag == "--limit" => n.parse().map_err(|_| "--limit needs a number")?,
        _ => return Err("usage: plangraph doctor site [--limit N]".into()),
    };
    let report = check::scan(home, cfg, &crate::host_sync::release::state_path(home));
    for f in report.findings.iter().take(limit) {
        println!("UNMANAGED {} {}", f.kind.label(), f.shown);
    }
    if report.findings.len() > limit {
        println!("... +{} more", report.findings.len() - limit);
    }
    let line = check::summary(&report);
    println!("{line}");
    let build = check::rust_build_drift(home);
    for row in &build {
        println!("RUST-BUILD {row}");
    }
    let exit = i32::from(!report.findings.is_empty() || !build.is_empty());
    record(
        home,
        json!({"command": "doctor-site", "summary": line, "exit": exit}),
    );
    Ok(exit)
}

fn keeper_cli(home: &Path, cfg: &SiteConfig, args: &[String]) -> Result<i32, String> {
    let (role, rest) = args
        .split_first()
        .ok_or("usage: plangraph keeper --as ROLE ARGS...")?;
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let inv = keeper_as::plan(home, cfg, role, rest, &cwd)?;
    let started = std::time::Instant::now();
    let exit = keeper_as::execute(&inv)?;
    record(
        home,
        json!({"command": "keeper-as", "role": role, "verb": rest.first(),
               "exit": exit, "ms": started.elapsed().as_millis() as u64}),
    );
    Ok(exit)
}

struct ResumeArgs {
    role: String,
    project: Option<String>,
    card: Option<PathBuf>,
    trees: Vec<PathBuf>,
    since: Option<chrono::DateTime<chrono::Utc>>,
    snapshot: Option<PathBuf>,
    base: String,
    job: Option<PathBuf>,
}

const RESUME_USAGE: &str = "usage: plangraph resume-digest --role ROLE [--project P] [--card FILE] [--tree DIR]... [--since RFC3339] [--snapshot FILE] [--base REF] [--job DIR]";

fn resume_args(args: &[String]) -> Result<ResumeArgs, String> {
    let mut a = ResumeArgs {
        role: String::new(),
        project: None,
        card: None,
        trees: Vec::new(),
        since: None,
        snapshot: None,
        base: "origin/main".into(),
        job: None,
    };
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let v = it.next().ok_or(RESUME_USAGE)?.clone();
        match flag.as_str() {
            "--role" => a.role = v,
            "--project" => a.project = Some(v),
            "--card" => a.card = Some(v.into()),
            "--tree" => a.trees.push(v.into()),
            "--snapshot" => a.snapshot = Some(v.into()),
            "--base" => a.base = v,
            "--job" => a.job = Some(v.into()),
            "--since" => {
                let t = chrono::DateTime::parse_from_rfc3339(&v)
                    .map_err(|_| "--since needs RFC 3339")?;
                a.since = Some(t.with_timezone(&chrono::Utc));
            }
            _ => return Err(RESUME_USAGE.into()),
        }
    }
    if a.role.is_empty() {
        return Err(RESUME_USAGE.into());
    }
    Ok(a)
}

fn resume_cli(home: &Path, cfg: &SiteConfig, args: &[String]) -> Result<i32, String> {
    let a = resume_args(args)?;
    let now = chrono::Utc::now();
    let snap_path = a
        .snapshot
        .clone()
        .unwrap_or_else(|| expand(home, &cfg.paths.keeper_snapshot));
    let snapshot = std::fs::read_to_string(&snap_path)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok());
    let card = a
        .card
        .as_ref()
        .and_then(|p| std::fs::read_to_string(p).ok());
    let mut lines = match &snapshot {
        Some(snap) => {
            let fallback = std::fs::metadata(&snap_path)
                .and_then(|m| m.modified())
                .map(chrono::DateTime::<chrono::Utc>::from)
                .unwrap_or(now);
            let project = a
                .project
                .clone()
                .or_else(|| cfg.resume.projects.get(&a.role).cloned());
            resume::keeper_section(&resume::KeeperInput {
                snapshot: snap,
                generated_fallback: fallback,
                role: &a.role,
                project: project.as_deref(),
                card: card.as_deref(),
                now,
                stale_minutes: cfg.resume.stale_minutes,
                aliases: &cfg.resume.role_aliases,
            })
        }
        None => vec![
            "== Keeper".into(),
            "note: no readable keeper snapshot".into(),
        ],
    };
    let trees = if a.trees.is_empty() {
        vec![std::env::current_dir().map_err(|e| e.to_string())?]
    } else {
        a.trees.clone()
    };
    lines.push(match a.since {
        Some(t) => format!(
            "== Git {} tree(s), commits since {}",
            trees.len(),
            t.format("%Y-%m-%dT%H:%MZ")
        ),
        None => format!("== Git {} tree(s), last 3 commits", trees.len()),
    });
    let mut python_rows = Vec::new();
    for tree in &trees {
        lines.extend(resume_git::tree_summary(tree, &a.base, a.since));
        let rows = resume_git::python_days(tree, now);
        lines.extend(rows.iter().cloned());
        python_rows.extend(rows);
    }
    if let Some(job) = &a.job {
        lines.push("== Waits".into());
        lines.extend(crate::watchers::digest(job).map_err(|e| e.to_string())?);
    }
    lines.push("== Oversight".into());
    match crate::oversight::open_inbox(home, now.timestamp()) {
        Ok(findings) => lines.extend(findings),
        Err(error) => lines.push(format!("OVERSIGHT BLIND {error}")),
    }
    for line in &lines {
        println!("{line}");
    }
    let flags = ["STALE", "EXPIRED", "LAPSED"]
        .iter()
        .filter(|f| lines.iter().any(|l| l.contains(*f)))
        .collect::<Vec<_>>();
    record(
        home,
        json!({"command": "resume-digest", "role": a.role, "flags": flags, "python": python_rows, "exit": 0}),
    );
    Ok(0)
}
