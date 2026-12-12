//! `pg-spawnd session-lifecycle successor <ready marker>|pre-shutdown|boot-resume|retire`.

use super::{
    lifecycle::{read_json, row_is_live, worker_is_live, Ctx, Host, CONFIRM_S},
    retire,
    shutdown::{boot_resume, pre_shutdown, Resume},
    stalled,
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
    "usage: session-lifecycle successor <ready-marker.json> | pre-shutdown | boot-resume | retire | watch-stalled";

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

impl Machine {
    /// The daemon's current session-to-worker mapping.
    fn workers(&self) -> Value {
        let roster = var("CLAUDE_DAEMON_ROSTER")
            .map_or_else(|| self.config.join("daemon/roster.json"), PathBuf::from);
        read_json(&roster).map_or(Value::Null, |mut row| row["workers"].take())
    }
}

impl Host for Machine {
    fn roster(&self) -> io::Result<Vec<Value>> {
        agent_roster()
    }

    fn live(&self, row: &Value) -> bool {
        row_is_live(row, &self.workers(), &process_start)
    }

    fn run(&self, argv: &[String]) -> io::Result<(i32, String)> {
        self.run_captured(argv).map(|(code, out, _)| (code, out))
    }

    fn run_captured(&self, argv: &[String]) -> io::Result<(i32, String, String)> {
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
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ))
    }

    fn attended(&self, session_id: &str, window_s: u64) -> bool {
        let home = std::env::home_dir().unwrap_or_default();
        let marker = super::card::guard_dir(&home).join(format!("{session_id}.attended.json"));
        crate::session::is_attended_for_stop(&marker, window_s, self.now())
    }

    fn handoff_check(&self) -> Result<(), String> {
        let sibling = std::env::current_exe()
            .ok()
            .map(|path| path.with_file_name("plangraph"));
        let program = sibling
            .filter(|path| path.is_file())
            .unwrap_or_else(|| "plangraph".into());
        let (rc, output) = self
            .run(&[
                program.to_string_lossy().into_owned(),
                "oversight".into(),
                "handoff-check".into(),
            ])
            .map_err(|e| format!("oversight handoff-check unavailable: {e}"))?;
        if rc == 0 {
            return Ok(());
        }
        Err(format!(
            "oversight handoff-check refused ({rc}): {}",
            output.trim()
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
        if let Some(mut argv) = push_command() {
            argv.push(line.to_owned());
            let _ = self.run(&argv);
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

/// The alert push command as argv: `ROUTER_LIVENESS_PUSH_CMD` split on spaces, else the
/// top-level `alert_cmd` of the liveness router.toml (a string or an array of strings).
fn push_command() -> Option<Vec<String>> {
    if let Some(command) = var("ROUTER_LIVENESS_PUSH_CMD") {
        return Some(command.split_whitespace().map(str::to_owned).collect());
    }
    let config = std::env::home_dir()?.join(".config/plangraph/liveness/router.toml");
    parse_alert_cmd(&fs::read_to_string(config).ok()?)
}

/// The first `alert_cmd` of a router.toml text, top level or under its `[[targets]]`: a string or an array of strings.
fn parse_alert_cmd(text: &str) -> Option<Vec<String>> {
    let value = text.lines().find_map(|line| {
        line.trim()
            .strip_prefix("alert_cmd")?
            .trim_start()
            .strip_prefix('=')
            .map(|v| v.trim().to_owned())
    })?;
    let argv: Vec<String> = if value.starts_with('[') {
        serde_json::from_str(&value).ok()?
    } else {
        value
            .trim_matches('"')
            .split_whitespace()
            .map(str::to_owned)
            .collect()
    };
    (!argv.is_empty()).then_some(argv)
}

/// Read required roles from an explicit file or a configured fleet ops directory.
fn required_roles(ops: &Path) -> Result<Vec<String>, String> {
    let path = match var("ROUTING_REQUIRED_ROLES") {
        Some(path) => PathBuf::from(path),
        None if ops.is_dir() => ops.join("required-roles.json"),
        None => {
            return Err(format!(
                "fleet ops directory {} unavailable. Set PLANGRAPH_FLEET_OPS to the router ops directory",
                ops.display()
            ));
        }
    };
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
    let local = var("FLEET_LOCAL_HOST").unwrap_or_else(crate::session::local_hostname);
    let ctx = Ctx {
        host: local,
        state: state.clone(),
        launcher: vec![exe, "session".to_owned()],
        confirm_s: CONFIRM_S,
        step_s: 5.0,
    };
    let host = Machine { config, state };
    match args.first().map(String::as_str) {
        Some("watch-stalled") => {
            let watchdog_ops = match args {
                [_] => None,
                [_, flag, path] if flag == "--watchdog" => Path::new(path)
                    .parent()
                    .and_then(Path::parent)
                    .map(|root| root.join("ops")),
                _ => {
                    eprintln!("{USAGE}");
                    return 2;
                }
            };
            let result = required_roles(watchdog_ops.as_deref().unwrap_or(ops)).and_then(|roles| {
                let workers = host.workers();
                stalled::check(&host, &ctx, &host.config, &roles, |row| {
                    worker_is_live(row, &workers, &process_start)
                })
                .map_err(|error| error.to_string())
            });
            match result {
                Ok(()) => 0,
                Err(error) => {
                    host.alert(&format!("watch-stalled: {error}"));
                    1
                }
            }
        }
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
        Some("retire") if args.len() == 1 => {
            let roles = match required_roles(ops) {
                Ok(roles) => roles,
                Err(error) => {
                    host.alert(&error);
                    return 1;
                }
            };
            let mut failed = false;
            for r in retire::retire_older(&host, &ctx, &roles) {
                println!(
                    "session-lifecycle: {}: retired {}",
                    r.role,
                    r.retired.join(" ")
                );
                if !r.failed.is_empty() {
                    failed = true;
                    host.alert(&format!(
                        "retire {}: could not stop {}",
                        r.role,
                        r.failed.join(" ")
                    ));
                }
            }
            i32::from(failed)
        }
        _ => {
            eprintln!("{USAGE}");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::parse_alert_cmd;

    #[test]
    fn alert_cmd_is_read_as_an_array_or_a_string_anywhere_in_the_file() {
        let array = "alert_cmd = [\"sh\", \"-c\", \"echo $1\", \"liveness\"]\n[[targets]]\nalert_cmd = [\"no\"]\n";
        assert_eq!(
            parse_alert_cmd(array).unwrap(),
            ["sh", "-c", "echo $1", "liveness"]
        );
        assert_eq!(
            parse_alert_cmd("alert_cmd = \"push now\"\n").unwrap(),
            ["push", "now"]
        );
        let deployed =
            "[[targets]]\nname = \"r\"\nalert_cmd = [\"sh\", \"-c\", \"echo $1\", \"liveness\"]\n";
        assert_eq!(
            parse_alert_cmd(deployed).unwrap(),
            ["sh", "-c", "echo $1", "liveness"]
        );
        assert_eq!(parse_alert_cmd("alert_cmd = []\n"), None);
    }
}
