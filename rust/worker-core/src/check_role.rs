//! The model-less `check` role: validate a check card, preflight the host and run argv.
//!
//! A check card names one exact `sha` and either argv `commands` or one `ci_select`
//! class. The role has no model leg: it makes sure the commit is present (fetching it
//! from `origin` when it is not), checks it out in a disposable detached worktree, runs
//! [`pg-spawnd steps`](crate::remote_steps) there after `plangraph env check`, then
//! publishes a receipt bound to that sha. The caller's own checkout is never tested.

use crate::fast_check_stamp::{publish, Check};
use crate::hash::hash_bytes;
use crate::redact;
use crate::remote_steps::{run_collect, EnsureCommit, Plan, RunReport, Step};
use crate::worktree::Detached;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read, Write};
use std::path::Path;

/// The exit code of a refusal before any command runs (one value with `plangraph env check`).
pub use crate::env_check::PREFLIGHT_EXIT;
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
/// The classes whose selected commands may include `cargo test`.
const RUST_CLASSES: [&str; 4] = ["entry-set", "rust", "rust-worker", "rust-spike"];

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
        let raw: Raw =
            serde_json::from_str(text).map_err(|e| format!("check card invalid: {e}"))?;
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
        Ok(CheckRole {
            head,
            source,
            required_clis,
        })
    }

    /// The argv steps, with the `ci_select` class run through the existing selector.
    ///
    /// The selector diffs `origin/main...<sha>`, so a head of several commits selects the
    /// tests of all of them, as CI does; a stale `origin/main` only selects more.
    pub fn commands(&self, repo: &Path, python: &str) -> Vec<Vec<String>> {
        match &self.source {
            Source::Commands(commands) => commands.clone(),
            Source::CiSelect(class) => {
                let mut argv = vec![
                    python.to_owned(),
                    "tools/ci_select.py".into(),
                    "entry-set".into(),
                    "--root".into(),
                    repo.display().to_string(),
                    "--base".into(),
                    "origin/main".into(),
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

    /// The CLIs the preflight requires: the card's `required_clis`, `git`, each command's
    /// program when it is named without a path, and `cargo` for a class that may run Rust.
    pub fn required(&self) -> Vec<String> {
        let mut names = self.required_clis.clone();
        names.push("git".into());
        match &self.source {
            Source::Commands(commands) => names.extend(
                commands
                    .iter()
                    .map(|argv| argv[0].clone())
                    .filter(|program| !program.contains(['/', '\\'])),
            ),
            Source::CiSelect(class) if RUST_CLASSES.contains(&class.as_str()) => {
                names.push("cargo".into())
            }
            Source::CiSelect(_) => {}
        }
        let mut seen = BTreeSet::new();
        names.retain(|name| seen.insert(name.clone()));
        names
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
    /// `repo` is the disposable checkout of the card's sha.
    pub fn plan(&self, repo: &Path, python: &str, plangraph: &str) -> Plan {
        let preflight = vec![
            plangraph.to_owned(),
            "env".into(),
            "check".into(),
            "--repo".into(),
            repo.display().to_string(),
            "--python".into(),
            python.to_owned(),
            "--require".into(),
            self.required().join(","),
        ];
        let mut steps = vec![argv_step(preflight, Some(PREFLIGHT_EXIT))];
        steps.extend(
            self.commands(repo, python)
                .into_iter()
                .map(|argv| argv_step(argv, None)),
        );
        plan_in(repo, steps)
    }
}

fn plan_in(cwd: &Path, steps: Vec<Step>) -> Plan {
    Plan {
        host_env_defaults: false,
        env_file: None,
        cwd: Some(cwd.display().to_string()),
        keep_going: false,
        steps,
    }
}

/// A step whose stdout and stderr both reach the kept output (the tail and the
/// preflight's named failure live on stderr).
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
        merge_stderr: true,
    }
}

/// The one-step plan that makes `head` present in `repo`, through the step engine's
/// commit-presence fallback: a missing commit is fetched from `origin` by its sha.
pub fn commit_plan(repo: &Path, head: &str) -> Plan {
    let fetch = [
        "git",
        "fetch",
        "--no-write-fetch-head",
        "-q",
        "origin",
        "--",
        head,
    ];
    let step = Step {
        argv: None,
        ensure_commit: Some(EnsureCommit {
            sha: head.to_owned(),
            fetch_argv: fetch.map(String::from).to_vec(),
        }),
        ..argv_step(Vec::new(), None)
    };
    plan_in(repo, vec![step])
}

/// The saved result of a check role; the spawner merges it into the run record.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CheckRun {
    pub run_kind: &'static str,
    pub head_sha: String,
    pub status: &'static str,
    pub exit_code: i32,
    /// `ok`, or `failed:<named check>` when the run refused before the commands
    /// (`commit`, `checkout`, or a `plangraph env check` name such as `venv`).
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

/// A refusal before any command ran: the named check, its detail and its wall seconds.
struct Refusal {
    name: String,
    detail: Option<String>,
    seconds: f64,
}

fn preflight_refusal(output: &str, seconds: f64) -> Refusal {
    const MARKER: &str = "env check failed: ";
    let Some(line) = output.lines().find(|line| line.contains(MARKER)) else {
        return Refusal {
            name: "env-check".into(),
            detail: None,
            seconds,
        };
    };
    let detail = line
        .split_once(MARKER)
        .map(|(_, rest)| rest.trim())
        .unwrap_or("");
    let name = detail.split(':').next().unwrap_or("env-check").trim();
    Refusal {
        name: if name.is_empty() { "env-check" } else { name }.into(),
        detail: (!detail.is_empty()).then(|| detail.to_owned()),
        seconds,
    }
}

fn run_of(role: &CheckRole, output: &str) -> CheckRun {
    let tail = redact::redacted_tail(output, TAIL_LINES, redact::MAX_TAIL_BYTES);
    CheckRun {
        run_kind: RUN_KIND,
        head_sha: role.head.clone(),
        status: "completed",
        exit_code: 0,
        preflight: "ok".into(),
        checks: Vec::new(),
        output_hash: hash_bytes(tail.as_bytes()),
        tail,
        stamp: None,
        error: None,
    }
}

fn refused(role: &CheckRole, refusal: Refusal, output: &str) -> CheckRun {
    CheckRun {
        status: "refused",
        exit_code: PREFLIGHT_EXIT,
        preflight: format!("failed:{}", refusal.name),
        checks: vec![CheckLine {
            label: refusal.name,
            rc: PREFLIGHT_EXIT,
            seconds: refusal.seconds,
        }],
        error: refusal.detail,
        ..run_of(role, output)
    }
}

fn result_of(role: &CheckRole, report: &RunReport, output: &str) -> CheckRun {
    let Some(first) = report.steps.first() else {
        return refused(
            role,
            Refusal {
                name: "host".into(),
                detail: Some("the check plan did not run".into()),
                seconds: 0.0,
            },
            output,
        );
    };
    if first.code == PREFLIGHT_EXIT {
        return refused(role, preflight_refusal(output, first.seconds), output);
    }
    let checks = report
        .steps
        .iter()
        .skip(1)
        .zip(role.labels())
        .map(|(step, label)| CheckLine {
            label,
            rc: step.code,
            seconds: step.seconds,
        })
        .collect();
    CheckRun {
        status: if report.exit_code == 0 {
            "completed"
        } else {
            "failed"
        },
        exit_code: report.exit_code,
        checks,
        ..run_of(role, output)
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
    let (mut repo, mut python, mut plangraph) =
        (".".to_owned(), "python3".to_owned(), "plangraph".to_owned());
    let mut words = args.iter();
    while let Some(word) = words.next() {
        let value = words
            .next()
            .ok_or_else(|| format!("{word} needs a value"))?;
        match word.as_str() {
            "--repo" => repo = value.clone(),
            "--python" => python = value.clone(),
            "--plangraph" => plangraph = value.clone(),
            _ => return Err(format!("unknown check option: {word}")),
        }
    }
    Ok((repo, python, plangraph))
}

/// Make the commit present, check it out disposably, run the plan there and remove the
/// checkout. A failure before the plan is a refusal named `commit` or `checkout`; a
/// checkout Git could not remove is reported in the returned cleanup error.
fn run_at_head(
    role: &CheckRole,
    repo: &Path,
    python: &str,
    plangraph: &str,
    out: &mut dyn Write,
) -> (Result<RunReport, Refusal>, Option<String>) {
    let present = run_collect(&commit_plan(repo, &role.head), out);
    if present.exit_code != 0 {
        let refusal = Refusal {
            name: "commit".into(),
            detail: Some(format!(
                "commit: {} is not in the target repository and could not be fetched from origin",
                role.head
            )),
            seconds: present.steps.first().map_or(0.0, |step| step.seconds),
        };
        return (Err(refusal), None);
    }
    let checkout = match Detached::add(repo, &role.head, "role") {
        Ok(checkout) => checkout,
        Err(error) => {
            let refusal = Refusal {
                name: "checkout".into(),
                detail: Some(format!("checkout: {error}")),
                seconds: 0.0,
            };
            return (Err(refusal), None);
        }
    };
    let report = run_collect(&role.plan(checkout.path(), python, plangraph), out);
    let cleanup = checkout
        .remove()
        .err()
        .map(|error| format!("checkout cleanup: {error}"));
    (Ok(report), cleanup)
}

fn add_error(result: &mut CheckRun, error: String) {
    result.error = Some(match result.error.take() {
        Some(existing) => format!("{existing}; {error}"),
        None => error,
    });
}

/// Read a check card, test its sha in a disposable checkout through the step engine,
/// publish a receipt for the sha and print the result JSON. Returns the run's exit code.
pub fn execute(args: &[String], mut input: impl Read, out: &mut dyn Write) -> Result<i32, String> {
    let (repo, python, plangraph) = parse_args(args)?;
    let mut text = String::new();
    input.read_to_string(&mut text).map_err(|e| e.to_string())?;
    let role = CheckRole::parse(&text)?;
    let repo = Path::new(&repo);
    let mut tee = Tee {
        out,
        capture: Vec::new(),
    };
    let (outcome, cleanup) = run_at_head(&role, repo, &python, &plangraph, &mut tee);
    let capture = std::mem::take(&mut tee.capture);
    let output = String::from_utf8_lossy(&capture);
    let mut result = match outcome {
        Ok(report) => result_of(&role, &report, &output),
        Err(refusal) => refused(&role, refusal, &output),
    };
    if let Some(error) = cleanup {
        add_error(&mut result, error);
    }
    let checks: Vec<Check> = result.checks.iter().map(CheckLine::to_check).collect();
    match publish(repo, &role.head, &checks) {
        Ok(path) => result.stamp = Some(path.display().to_string()),
        Err(error) => add_error(&mut result, format!("stamp: {error}")),
    }
    let line = serde_json::to_string(&result).map_err(|e| e.to_string())?;
    writeln!(tee.out, "{line}").map_err(|e| e.to_string())?;
    tee.out.flush().map_err(|e| e.to_string())?;
    Ok(result.exit_code)
}

#[cfg(test)]
mod tests;
