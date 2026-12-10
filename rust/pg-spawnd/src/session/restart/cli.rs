//! `pg-spawnd session-lifecycle successor <ready marker>|pre-shutdown|boot-resume`.

use super::{
    lifecycle::{read_json, row_is_live, Ctx, Host, CONFIRM_S},
    shutdown::{boot_resume, pre_shutdown, Resume},
    successor::{self, Outcome},
};
use crate::session::{agent_roster, paths::var, process};
use serde_json::Value;
use std::{
    fs,
    io::{self, BufRead},
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const USAGE: &str =
    "usage: session-lifecycle successor <ready-marker.json> | pre-shutdown | boot-resume";

/// Field 22 of /proc/<pid>/stat, the process start time the daemon roster records.
fn process_start(pid: i64) -> Option<String> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, after_name) = stat.rsplit_once(')')?;
    after_name.split_whitespace().nth(19).map(str::to_owned)
}

struct Machine {
    config: PathBuf,
    state: PathBuf,
}

impl Host for Machine {
    fn roster(&self) -> io::Result<Vec<Value>> {
        agent_roster()
    }

    fn live(&self, row: &Value) -> bool {
        let roster = var("CLAUDE_DAEMON_ROSTER")
            .map_or_else(|| self.config.join("daemon/roster.json"), PathBuf::from);
        let workers = read_json(&roster).map_or(Value::Null, |r| r["workers"].clone());
        row_is_live(row, &workers, &process_start)
    }

    fn run(&self, argv: &[String]) -> io::Result<(i32, String)> {
        let (program, rest) = argv
            .split_first()
            .ok_or_else(|| io::Error::other("empty command"))?;
        let out = process::capture(
            Command::new(program)
                .args(rest)
                .env("FLEET_DEFER_RECORD", "1"),
            None,
            Duration::from_secs(120),
        )?;
        Ok((
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
        ))
    }

    fn assistant_turn(&self, session_id: &str) -> bool {
        let Ok(projects) = fs::read_dir(self.config.join("projects")) else {
            return false;
        };
        projects.flatten().any(|dir| {
            fs::File::open(dir.path().join(format!("{session_id}.jsonl"))).is_ok_and(|f| {
                io::BufReader::new(f)
                    .lines()
                    .map_while(Result::ok)
                    .any(|l| l.contains("\"type\":\"assistant\""))
            })
        })
    }

    fn alert(&self, line: &str) {
        eprintln!("session-lifecycle: {line}");
        // The L0 inbox the watchdog alerts to, unless the watchdog's own override is set.
        let path =
            var("CTX_WATCHDOG_INBOX").map_or_else(|| self.state.join("inbox/L0.md"), PathBuf::from);
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let entry = format!("{} session-lifecycle: {line}\n", self.now() as i64);
        if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = io::Write::write_all(&mut file, entry.as_bytes());
        }
        if let Some(push) = push_command() {
            let mut words = push
                .split_whitespace()
                .map(str::to_owned)
                .collect::<Vec<_>>();
            if !words.is_empty() {
                words.push(line.to_owned());
                let _ = self.run(&words);
            }
        }
    }

    fn now(&self) -> f64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64())
    }

    fn wait(&self, seconds: f64) {
        std::thread::sleep(Duration::from_secs_f64(seconds));
    }
}

/// The alert push command: `ROUTER_LIVENESS_PUSH_CMD`, else `alert_cmd` of the liveness
/// router.toml (a line `alert_cmd = "<command>"`).
fn push_command() -> Option<String> {
    if let Some(command) = var("ROUTER_LIVENESS_PUSH_CMD") {
        return Some(command);
    }
    let config = std::env::home_dir()?.join(".config/plangraph/liveness/router.toml");
    let text = fs::read_to_string(config).ok()?;
    text.lines().find_map(|line| {
        let value = line
            .trim()
            .strip_prefix("alert_cmd")?
            .trim_start()
            .strip_prefix('=')?;
        Some(value.trim().trim_matches('"').to_owned()).filter(|v| !v.is_empty())
    })
}

/// The required roles; an unreadable or malformed list is an error, never an empty one.
fn required_roles(ops: &Path) -> Result<Vec<String>, String> {
    let path = var("ROUTING_REQUIRED_ROLES")
        .map_or_else(|| ops.join("required-roles.json"), PathBuf::from);
    let bytes = fs::read(&path)
        .map_err(|e| format!("required roles {} unreadable: {e}", path.display()))?;
    serde_json::from_slice::<Vec<String>>(&bytes)
        .map_err(|e| format!("required roles {} malformed: {e}", path.display()))
}

fn boot_id() -> String {
    fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .map_or_else(|_| String::new(), |s| s.trim().to_owned())
}

pub fn main(args: &[String], ops: &Path) -> i32 {
    let home = std::env::home_dir().unwrap_or_default();
    let state =
        var("ROUTING_STATE_DIR").map_or_else(|| home.join(".local/state/routing"), PathBuf::from);
    let config = var("CLAUDE_CONFIG_DIR").map_or_else(|| home.join(".claude"), PathBuf::from);
    let exe = std::env::current_exe()
        .map_or_else(|_| "pg-spawnd".to_owned(), |p| p.display().to_string());
    let ctx = Ctx {
        state: state.clone(),
        launcher: vec![exe, "session".to_owned()],
        confirm_s: CONFIRM_S,
        step_s: 5.0,
    };
    let host = Machine { config, state };
    match args.first().map(String::as_str) {
        Some("successor") if args.len() == 2 => {
            match successor::run(&host, &ctx, Path::new(&args[1])) {
                Outcome::Started(id) => {
                    println!("session-lifecycle: successor {id}");
                    0
                }
                Outcome::Skipped(why) => {
                    println!("session-lifecycle: skipped: {why}");
                    0
                }
                Outcome::Failed(why) => {
                    eprintln!("session-lifecycle: failed: {why}");
                    1
                }
            }
        }
        Some("pre-shutdown") if args.len() == 1 => {
            let roles = match required_roles(ops) {
                Ok(roles) => roles,
                Err(error) => {
                    host.alert(&error);
                    return 1;
                }
            };
            let results = pre_shutdown(&host, &ctx, &roles);
            for (role, result) in &results {
                match result {
                    Ok(path) => println!("session-lifecycle: {role} handoff {}", path.display()),
                    Err(error) => eprintln!("session-lifecycle: {role}: {error}"),
                }
            }
            i32::from(results.iter().any(|(_, r)| r.is_err()))
        }
        Some("boot-resume") if args.len() == 1 => {
            let id = boot_id();
            let roles = match required_roles(ops) {
                Ok(roles) => roles,
                Err(error) => {
                    host.alert(&error);
                    return 1;
                }
            };
            let mut failed = false;
            for role in roles {
                let outcome = boot_resume(&host, &ctx, &role, &id);
                failed |= matches!(outcome, Resume::Failed(_));
                println!("session-lifecycle: {role}: {outcome:?}");
            }
            i32::from(failed)
        }
        _ => {
            eprintln!("{USAGE}");
            2
        }
    }
}
