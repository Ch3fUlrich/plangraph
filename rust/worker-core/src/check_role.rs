//! The model-less `check` role: validate a check card, preflight the host and run argv.
//!
//! A check card names one exact `sha` and either argv `commands` or one `ci_select`
//! class. The role has no model leg: it runs [`pg-spawnd steps`](crate::remote_steps)
//! after `plangraph env check`, then publishes a receipt bound to that sha.

use crate::fast_check_stamp::{publish, Check};
use crate::hash::hash_bytes;
use crate::redact;
use crate::remote_steps::{run_collect, Plan, Step};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::path::Path;

/// The exit code the role uses when the preflight or a command refuses before tests finish.
pub const PREFLIGHT_EXIT: i32 = 20;
/// The saved run kind of a check role (documented in docs/SPAWNER.md).
pub const RUN_KIND: &str = "check";
/// Lines kept from the combined step output.
pub const TAIL_LINES: usize = 80;
/// The `ci_select` classes a card may name: the selector's suites plus its entry set.
pub const CLASSES: [&str; 7] = [
    "entry-set",
    "pytest",
    "pytest-postgres",
    "rust",
    "rust-worker",
    "rust-spike",
    "browser",
];

/// Where a check card's argv comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// Explicit argv commands, each already split (never shell text).
    Commands(Vec<Vec<String>>),
    /// One class run through the existing `tools/ci_select.py entry-set` selector.
    CiSelect(String),
}

/// A validated check card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckRole {
    pub head: String,
    pub source: Source,
    /// CLIs the preflight must find on the target before a command runs.
    pub required_clis: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct Raw {
    sha: Option<String>,
    #[serde(default)]
    commands: Option<Vec<Vec<String>>>,
    #[serde(default)]
    ci_select: Option<String>,
    #[serde(default)]
    required_clis: Option<Vec<String>>,
}

fn full_sha(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

impl CheckRole {
    /// Parse and validate a card: one full sha and exactly one command source.
    pub fn parse(text: &str) -> Result<Self, String> {
        let raw: Raw = serde_json::from_str(text).map_err(|e| format!("check card invalid: {e}"))?;
        let head = raw
            .sha
            .filter(|sha| full_sha(sha))
            .ok_or("check card needs a full 40- or 64-hex sha")?;
        let source = match (raw.commands, raw.ci_select) {
            (Some(commands), None) => {
                if commands.is_empty() {
                    return Err("check card commands are empty".into());
                }
                for command in &commands {
                    if command.is_empty() || command[0].is_empty() {
                        return Err("check card command has an empty argv".into());
                    }
                    if command.iter().any(|word| word.contains('\0')) {
                        return Err("check card command has a NUL argument".into());
                    }
                }
                Source::Commands(commands)
            }
            (None, Some(class)) => {
                if !CLASSES.contains(&class.as_str()) {
                    return Err(format!("unknown ci_select class: {class}"));
                }
                Source::CiSelect(class)
            }
            _ => return Err("check card needs exactly one of commands or ci_select".into()),
        };
        let required_clis = raw.required_clis.unwrap_or_default();
        for name in &required_clis {
            if name.trim().is_empty() || name.contains(',') || name.contains('\0') {
                return Err("check card required_clis has an invalid name".into());
            }
        }
        Ok(CheckRole { head, source, required_clis })
    }

    /// The argv steps, with the `ci_select` class run through the existing selector.
    pub fn commands(&self, repo: &Path, python: &str) -> Vec<Vec<String>> {
        match &self.source {
            Source::Commands(commands) => commands.clone(),
            Source::CiSelect(class) => {
                let base = format!("{}^", self.head);
                let mut argv = vec![
                    python.to_owned(),
                    "tools/ci_select.py".into(),
                    "entry-set".into(),
                    "--root".into(),
                    repo.display().to_string(),
                    "--base".into(),
                    base,
                    "--head".into(),
                    self.head.clone(),
                    "--run".into(),
                ];
                if class != "entry-set" {
                    argv.extend(["--class".into(), class.clone()]);
                }
                vec![argv]
            }
        }
    }

    /// The one label used for the receipt's check lines.
    pub fn labels(&self) -> Vec<String> {
        match &self.source {
            Source::CiSelect(class) => vec![class.clone()],
            Source::Commands(commands) => (1..=commands.len())
                .map(|index| format!("command-{index}"))
                .collect(),
        }
    }

    /// The `pg-spawnd steps` plan: `plangraph env check` first, then the commands.
    pub fn plan(&self, repo: &Path, python: &str, plangraph: &str) -> Plan {
        let mut preflight = vec![
            plangraph.to_owned(),
            "env".into(),
            "check".into(),
            "--repo".into(),
            repo.display().to_string(),
            "--python".into(),
            python.to_owned(),
        ];
        if !self.required_clis.is_empty() {
            preflight.extend(["--require".into(), self.required_clis.join(",")]);
        }
        let mut steps = vec![argv_step(preflight, Some(PREFLIGHT_EXIT))];
        steps.extend(self.commands(repo, python).into_iter().map(|argv| argv_step(argv, None)));
        Plan {
            host_env_defaults: false,
            env_file: None,
            cwd: Some(repo.display().to_string()),
            keep_going: false,
            steps,
        }
    }
}

fn argv_step(argv: Vec<String>, fail_code: Option<i32>) -> Step {
    Step {
        argv: Some(argv),
        env: BTreeMap::new(),
        stdin_text: None,
        stdin_hex: None,
        write_file: None,
        ensure_commit: None,
        receipt: None,
        cwd: None,
        fail_code,
    }
}

/// The saved result of a check role; the spawner merges it into the run record.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CheckRun {
    pub run_kind: &'static str,
    pub head_sha: String,
    pub status: &'static str,
    pub exit_code: i32,
    /// `ok`, or `failed:<named check>` when the preflight refused before the commands.
    pub preflight: String,
    pub checks: Vec<CheckLine>,
    pub tail: String,
    pub output_hash: String,
    pub stamp: Option<String>,
    pub error: Option<String>,
}

/// One receipt line: label, exit code and wall seconds.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CheckLine {
    pub label: String,
    pub rc: i32,
    pub seconds: f64,
}

impl CheckLine {
    fn to_check(&self) -> Check {
        Check {
            label: self.label.clone(),
            rc: self.rc,
            seconds: self.seconds,
        }
    }
}

fn preflight_error(output: &str) -> (String, Option<String>) {
    const MARKER: &str = "env check failed: ";
    let Some(line) = output.lines().find(|line| line.contains(MARKER)) else {
        return ("failed:env-check".into(), None);
    };
    let detail = line.split_once(MARKER).map(|(_, rest)| rest.trim()).unwrap_or("");
    let name = detail.split(':').next().unwrap_or("env-check").trim();
    let reason = if detail.is_empty() { None } else { Some(detail.to_owned()) };
    (format!("failed:{name}"), reason)
}

fn result_of(role: &CheckRole, report: &crate::remote_steps::RunReport, output: &str) -> CheckRun {
    let tail = redact::redacted_tail(output, TAIL_LINES, redact::MAX_TAIL_BYTES);
    let (preflight, failure_detail) = if report.steps.first().is_some_and(|s| s.code == PREFLIGHT_EXIT) {
        preflight_error(output)
    } else if report.steps.is_empty() {
        ("failed:host".into(), Some("the check plan did not run".into()))
    } else {
        ("ok".into(), None)
    };
    let labels = role.labels();
    let checks: Vec<CheckLine> = if preflight.starts_with("failed:") {
        vec![CheckLine {
            label: "env-check".into(),
            rc: PREFLIGHT_EXIT,
            seconds: report.steps.first().map_or(0.0, |step| step.seconds),
        }]
    } else {
        report
            .steps
            .iter()
            .skip(1)
            .zip(labels)
            .map(|(step, label)| CheckLine {
                label,
                rc: step.code,
                seconds: step.seconds,
            })
            .collect()
    };
    let status = if preflight.starts_with("failed:") {
        "refused"
    } else if report.exit_code == 0 {
        "completed"
    } else {
        "failed"
    };
    CheckRun {
        run_kind: RUN_KIND,
        head_sha: role.head.clone(),
        status,
        exit_code: report.exit_code,
        preflight,
        checks,
        tail: tail.clone(),
        output_hash: hash_bytes(tail.as_bytes()),
        stamp: None,
        error: failure_detail,
    }
}

/// A writer that keeps the combined output while it also reaches the caller's stream.
struct Tee<'a> {
    out: &'a mut dyn Write,
    capture: Vec<u8>,
}

impl Write for Tee<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.out.write_all(bytes)?;
        self.capture.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

fn parse_args(args: &[String]) -> Result<(String, String, String), String> {
    let (mut repo, mut python, mut plangraph) = (".".to_owned(), "python3".to_owned(), "plangraph".to_owned());
    let mut words = args.iter();
    while let Some(word) = words.next() {
        let value = words.next().ok_or_else(|| format!("{word} needs a value"))?;
        match word.as_str() {
            "--repo" => repo = value.clone(),
            "--python" => python = value.clone(),
            "--plangraph" => plangraph = value.clone(),
            _ => return Err(format!("unknown check option: {word}")),
        }
    }
    Ok((repo, python, plangraph))
}

/// Read a check card, run the preflight and commands through the step engine, publish a
/// receipt for the sha and print the result JSON. Returns the run's exit code.
pub fn execute(args: &[String], mut input: impl Read, out: &mut dyn Write) -> Result<i32, String> {
    let (repo, python, plangraph) = parse_args(args)?;
    let mut text = String::new();
    input.read_to_string(&mut text).map_err(|e| e.to_string())?;
    let role = CheckRole::parse(&text)?;
    let repo = Path::new(&repo);
    let plan = role.plan(repo, &python, &plangraph);
    let mut tee = Tee {
        out,
        capture: Vec::new(),
    };
    let report = run_collect(&plan, &mut tee);
    let capture = std::mem::take(&mut tee.capture);
    let output = String::from_utf8_lossy(&capture);
    let mut result = result_of(&role, &report, &output);
    let checks: Vec<Check> = result.checks.iter().map(CheckLine::to_check).collect();
    match publish(repo, &role.head, &checks) {
        Ok(path) => result.stamp = Some(path.display().to_string()),
        Err(error) => {
            result.error = Some(match result.error {
                Some(existing) => format!("{existing}; stamp: {error}"),
                None => format!("stamp: {error}"),
            });
        }
    }
    let line = serde_json::to_string(&result).map_err(|e| e.to_string())?;
    writeln!(tee.out, "{line}").map_err(|e| e.to_string())?;
    tee.out.flush().map_err(|e| e.to_string())?;
    Ok(result.exit_code)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn a_check_card_needs_a_full_sha_and_exactly_one_source() {
        let ok = format!(r#"{{"sha":"{SHA}","commands":[["true"]]}}"#);
        assert_eq!(
            CheckRole::parse(&ok).unwrap().source,
            Source::Commands(vec![vec!["true".into()]])
        );
        for bad in [
            r#"{"commands":[["true"]]}"#.to_owned(),
            r#"{"sha":"abc","commands":[["true"]]}"#.to_owned(),
            format!(r#"{{"sha":"{SHA}"}}"#),
            format!(r#"{{"sha":"{SHA}","commands":[],"ci_select":"rust"}}"#),
            format!(r#"{{"sha":"{SHA}","commands":[]}}"#),
            format!(r#"{{"sha":"{SHA}","commands":[[""]]}}"#),
            format!(r#"{{"sha":"{SHA}","commands":[["true"]],"ci_select":"rust"}}"#),
            format!(r#"{{"sha":"{SHA}","ci_select":"unknown"}}"#),
            format!(r#"{{"sha":"{SHA}","commands":[["true"]],"required_clis":["a,b"]}}"#),
        ] {
            assert!(CheckRole::parse(&bad).is_err(), "accepted {bad}");
        }
    }

    #[test]
    fn a_ci_select_class_uses_the_existing_entry_set_selector() {
        let role = CheckRole::parse(&format!(r#"{{"sha":"{SHA}","ci_select":"rust"}}"#)).unwrap();
        let argv = role.commands(Path::new("/repo"), "/venv/python").remove(0);
        assert_eq!(
            argv,
            [
                "/venv/python",
                "tools/ci_select.py",
                "entry-set",
                "--root",
                "/repo",
                "--base",
                &format!("{SHA}^"),
                "--head",
                SHA,
                "--run",
                "--class",
                "rust",
            ]
        );
        let plain = CheckRole::parse(&format!(r#"{{"sha":"{SHA}","ci_select":"entry-set"}}"#)).unwrap();
        assert!(!plain
            .commands(Path::new("/repo"), "python")
            .remove(0)
            .contains(&"--class".to_string()));
        assert_eq!(plain.labels(), vec!["entry-set".to_string()]);
    }

    #[test]
    fn the_plan_runs_the_env_preflight_first_with_exit_20() {
        let role = CheckRole::parse(&format!(
            r#"{{"sha":"{SHA}","commands":[["git","status"],["cargo","test"]],"required_clis":["git","cargo"]}}"#
        ))
        .unwrap();
        let plan = role.plan(Path::new("/repo"), "/venv/python", "plangraph");
        assert_eq!(plan.steps.len(), 3);
        assert_eq!(
            plan.steps[0].argv.as_deref(),
            Some(
                [
                    "plangraph",
                    "env",
                    "check",
                    "--repo",
                    "/repo",
                    "--python",
                    "/venv/python",
                    "--require",
                    "git,cargo",
                ]
                .map(String::from)
                .as_slice()
            )
        );
        assert_eq!(plan.steps[0].fail_code, Some(PREFLIGHT_EXIT));
        assert_eq!(
            plan.steps[1].argv.as_deref().unwrap(),
            ["git".to_owned(), "status".to_owned()].as_slice()
        );
        assert_eq!(plan.steps[2].fail_code, None);
        assert_eq!(role.labels(), vec!["command-1".to_string(), "command-2".to_string()]);
    }

    #[cfg(unix)]
    fn executable(dir: &Path, name: &str, body: &str) -> String {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        path.display().to_string()
    }

    #[cfg(unix)]
    #[test]
    fn a_passing_preflight_runs_every_command_and_publishes_a_green_receipt() {
        let (git_repo, head) = crate::testutil::repo();
        let tools = tempfile::tempdir().unwrap();
        let plangraph = executable(tools.path(), "plangraph", "exit 0");
        let marker = git_repo.path().join("ran");
        let card = format!(
            r#"{{"sha":"{head}","commands":[["touch","{}"],["true"]]}}"#,
            marker.display()
        );
        let mut out = Vec::new();
        let code = execute(
            &[
                "--repo".into(),
                git_repo.path().display().to_string(),
                "--python".into(),
                "python3".into(),
                "--plangraph".into(),
                plangraph,
            ],
            card.as_bytes(),
            &mut out,
        )
        .unwrap();
        assert_eq!(code, 0);
        assert!(marker.exists(), "commands ran after the preflight");
        let result: serde_json::Value =
            serde_json::from_slice(out.split(|b| *b == b'\n').filter(|l| !l.is_empty()).next_back().unwrap())
                .unwrap();
        assert_eq!(result["run_kind"], "check");
        assert_eq!(result["status"], "completed");
        assert_eq!(result["preflight"], "ok");
        assert_eq!(result["head_sha"], head);
        assert_eq!(result["checks"][0]["label"], "command-1");
        assert!(result["stamp"].is_string());
        assert!(crate::fast_check_stamp::green(git_repo.path(), &head));
    }

    #[cfg(unix)]
    #[test]
    fn a_failing_preflight_refuses_before_any_command_and_names_the_check() {
        let (git_repo, head) = crate::testutil::repo();
        let tools = tempfile::tempdir().unwrap();
        let plangraph = executable(
            tools.path(),
            "plangraph",
            "echo 'env check failed: venv: interpreter missing' >&2; exit 20",
        );
        let marker = git_repo.path().join("ran");
        let card = format!(
            r#"{{"sha":"{head}","commands":[["touch","{}"]]}}"#,
            marker.display()
        );
        let mut out = Vec::new();
        let code = execute(
            &[
                "--repo".into(),
                git_repo.path().display().to_string(),
                "--python".into(),
                "python3".into(),
                "--plangraph".into(),
                plangraph,
            ],
            card.as_bytes(),
            &mut out,
        )
        .unwrap();
        assert_eq!(code, PREFLIGHT_EXIT);
        assert!(!marker.exists(), "no command may run after a refused preflight");
        let result: serde_json::Value =
            serde_json::from_slice(out.split(|b| *b == b'\n').filter(|l| !l.is_empty()).next_back().unwrap())
                .unwrap();
        assert_eq!(result["status"], "refused");
        assert_eq!(result["preflight"], "failed:venv");
        assert!(result["error"].as_str().unwrap().contains("venv"));
        assert!(!crate::fast_check_stamp::green(git_repo.path(), &head));
    }

    #[cfg(unix)]
    #[test]
    fn a_red_command_publishes_a_red_receipt_with_its_exit_code() {
        let (git_repo, head) = crate::testutil::repo();
        let tools = tempfile::tempdir().unwrap();
        let plangraph = executable(tools.path(), "plangraph", "exit 0");
        let card = format!(r#"{{"sha":"{head}","commands":[["false"]]}}"#);
        let mut out = Vec::new();
        let code = execute(
            &[
                "--repo".into(),
                git_repo.path().display().to_string(),
                "--python".into(),
                "python3".into(),
                "--plangraph".into(),
                plangraph,
            ],
            card.as_bytes(),
            &mut out,
        )
        .unwrap();
        assert_eq!(code, 1);
        assert!(!crate::fast_check_stamp::green(git_repo.path(), &head));
    }
}
