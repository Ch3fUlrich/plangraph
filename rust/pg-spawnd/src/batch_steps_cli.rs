//! Parses `batch-steps` and drives the runner when given an admitted action provider.

#[path = "batch_steps_state.rs"]
mod state;

use crate::{
    lane_guard::valid_key,
    step_runner::{Limits, Outcome, StepActions},
};
use pg_worker_core::lockfile::LockGuard;
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashSet},
    fmt,
    io::Write,
    path::{Path, PathBuf},
};

const USAGE: &str = "usage: pg-spawnd batch-steps --repo DIR --batch-key KEY --item ITEM [--item ITEM ...] --base SHA --brief FILE --steps FILE --request FILE --ci-class-command FILE --train-join-command FILE";
const REQUIRED: [&str; 8] = [
    "--repo",
    "--batch-key",
    "--base",
    "--brief",
    "--steps",
    "--request",
    "--ci-class-command",
    "--train-join-command",
];

pub struct Args {
    pub repo: PathBuf,
    pub batch_key: String,
    pub items: Vec<String>,
    pub base: String,
    pub brief: PathBuf,
    pub steps: PathBuf,
    pub request: PathBuf,
    pub ci_class_command: PathBuf,
    pub train_join_command: PathBuf,
}

/// Facts pinned by the caller's admission checks. Keep the supervisor guard through dispatch.
pub struct Admitted {
    pub repo_slug: String,
    pub origin: String,
    pub run_id: String,
    pub host: String,
    pub lane: String,
    pub worktree: PathBuf,
    pub items: Vec<String>,
    pub base: String,
    pub journal: bool,
    pub _owner: LockGuard,
}

#[derive(Debug)]
pub enum Refusal {
    Usage(String),
    Binding(String),
    Output(String),
}

impl Refusal {
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::Usage(_) | Self::Binding(_) => 2,
            Self::Output(_) => 6,
        }
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage(reason) | Self::Binding(reason) | Self::Output(reason) => {
                formatter.write_str(reason)
            }
        }
    }
}

impl Args {
    fn parse(args: &[String]) -> Result<Self, Refusal> {
        let mut items = Vec::new();
        let mut unique = HashSet::new();
        let mut options = BTreeMap::new();
        let mut args = args.iter().map(String::as_str);
        while let Some(flag) = args.next() {
            if flag != "--item" && !REQUIRED.contains(&flag) {
                return Err(Refusal::Usage(format!("unknown option {flag}; {USAGE}")));
            }
            let value = args
                .next()
                .filter(|value| !value.starts_with("--") && !value.trim().is_empty())
                .ok_or_else(|| Refusal::Usage(format!("{flag} requires a value")))?;
            if flag == "--item" {
                if !valid_key(value) {
                    return Err(Refusal::Usage(format!("invalid item key {value}")));
                }
                if !unique.insert(value) {
                    return Err(Refusal::Usage(format!("duplicate item key {value}")));
                }
                if items.len() == 200 {
                    return Err(Refusal::Usage(
                        "at most 200 --item options are allowed".into(),
                    ));
                }
                items.push(value.to_owned());
            } else if options.insert(flag, value).is_some() {
                return Err(Refusal::Usage(format!("{flag} given twice")));
            }
        }
        if items.is_empty() {
            return Err(Refusal::Usage("at least one --item is required".into()));
        }
        let need = |flag: &str| {
            options
                .get(flag)
                .copied()
                .ok_or_else(|| Refusal::Usage(format!("{flag} is required")))
        };
        let path = |flag| {
            let path = PathBuf::from(need(flag)?);
            if !path.is_absolute() {
                return Err(Refusal::Usage(format!("{flag} needs an absolute path")));
            }
            Ok(path)
        };
        let base = need("--base")?;
        if base.len() != 40
            || !base
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(Refusal::Usage(
                "--base must be a 40-character lowercase commit SHA".into(),
            ));
        }
        let batch_key = need("--batch-key")?;
        if batch_key
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(Refusal::Usage(
                "--batch-key must be a nonempty key without whitespace".into(),
            ));
        }
        Ok(Self {
            repo: path("--repo")?,
            batch_key: batch_key.into(),
            items,
            base: base.into(),
            brief: path("--brief")?,
            steps: path("--steps")?,
            request: path("--request")?,
            ci_class_command: path("--ci-class-command")?,
            train_join_command: path("--train-join-command")?,
        })
    }
}

#[derive(Serialize)]
struct Receipt<'a> {
    batch_key: &'a str,
    steps: &'a Path,
    #[serde(flatten)]
    outcome: ReceiptOutcome,
}

#[derive(Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
enum ReceiptOutcome {
    Joined {
        train: String,
        manifest: String,
    },
    CiRed {
        head: String,
        pr: u64,
    },
    Failed {
        step: &'static str,
        step_index: usize,
        reason: String,
    },
    ReviewDeferred {
        head: String,
        stamp: String,
        step_index: usize,
        attempt: u32,
        cause: pg_worker_core::batch_steps::ReviewRouteCause,
    },
    FixRoundsExhausted {
        rounds: u32,
    },
    NotSaved {
        step_index: usize,
        reason: String,
    },
    Invalid {
        step: &'static str,
        step_index: usize,
        reason: String,
    },
}

impl ReceiptOutcome {
    fn report(outcome: Outcome) -> (i32, Self) {
        match outcome {
            Outcome::Joined { train, manifest } => (0, Self::Joined { train, manifest }),
            Outcome::CiRed { head, pr } => (3, Self::CiRed { head, pr }),
            Outcome::ReviewDeferred {
                head,
                stamp,
                step_index,
                attempt,
                cause,
            } => (
                pg_worker_core::run::record::REVIEW_UNSEATED_EXIT,
                Self::ReviewDeferred {
                    head,
                    stamp,
                    step_index,
                    attempt,
                    cause,
                },
            ),
            Outcome::Failed {
                step,
                step_index,
                reason,
            } => (
                4,
                Self::Failed {
                    step,
                    step_index,
                    reason,
                },
            ),
            Outcome::FixRoundsExhausted { rounds } => (5, Self::FixRoundsExhausted { rounds }),
            Outcome::NotSaved { step_index, reason } => (6, Self::NotSaved { step_index, reason }),
            Outcome::Invalid {
                step,
                step_index,
                reason,
            } => (
                7,
                Self::Invalid {
                    step,
                    step_index,
                    reason,
                },
            ),
        }
    }
}

fn command_args(argv: &[String], out: &mut dyn Write) -> Result<Option<Args>, Refusal> {
    if argv == ["--help"] {
        let output =
            |error: std::io::Error| Refusal::Output(format!("batch-steps output: {error}"));
        writeln!(out, "{USAGE}").map_err(output)?;
        out.flush().map_err(output)?;
        return Ok(None);
    }
    Args::parse(argv).map(Some)
}

fn check_feeder_hold() -> Result<(), Refusal> {
    let home = std::env::var_os("HOME")
        .filter(|home| Path::new(home).is_absolute())
        .ok_or_else(|| Refusal::Binding("batch-steps: an absolute HOME is required".into()))?;
    if pg_worker_core::host_launch::feeder_off(Path::new(&home)) {
        return Err(Refusal::Binding(
            "batch-steps: feeder.off holds batch launch".into(),
        ));
    }
    Ok(())
}

/// Apply the host's feeder hold before admitting or reading the named request.
pub fn dispatch_native<A: StepActions>(
    argv: &[String],
    maximum_reviews: u64,
    admit: impl FnOnce(&Args) -> Result<(Admitted, A), String>,
    out: &mut dyn Write,
    clock: &mut dyn FnMut() -> i64,
) -> Result<i32, Refusal> {
    let Some(args) = command_args(argv, out)? else {
        return Ok(0);
    };
    check_feeder_hold()?;
    run(args, maximum_reviews, admit, out, clock)
}

/// Run a parsed command after the caller's admission. The caller owns native admission and
/// passes the shared maximum review count; no action starts until the prefix is bound.
fn run<A: StepActions>(
    args: Args,
    maximum_reviews: u64,
    admit: impl FnOnce(&Args) -> Result<(Admitted, A), String>,
    out: &mut dyn Write,
    clock: &mut dyn FnMut() -> i64,
) -> Result<i32, Refusal> {
    let output = |error: std::io::Error| Refusal::Output(format!("batch-steps output: {error}"));
    let fix_rounds = maximum_reviews
        .checked_sub(1)
        .and_then(|count| u32::try_from(count).ok())
        .ok_or_else(|| Refusal::Binding("invalid writer review round limit".into()))?;
    let limits = Limits {
        fix_rounds,
        ..Limits::default()
    };
    let files = state::Files::open(&args).map_err(Refusal::Binding)?;
    let (admitted, mut actions) = admit(&args).map_err(Refusal::Binding)?;
    let (mut runner, mut sink, recovered) = files
        .open_runner(&args, &admitted, limits, &mut actions, clock)
        .map_err(Refusal::Binding)?;
    actions.restore(runner.steps()).map_err(Refusal::Binding)?;
    let outcome = if recovered {
        runner
            .deferred_outcome()
            .expect("verified deferred checkpoint")
    } else {
        runner.run(&mut actions, &mut sink, clock)
    };
    let (code, outcome) = ReceiptOutcome::report(outcome);
    let code = actions.finish(code).map_err(Refusal::Output)?;
    let receipt = Receipt {
        batch_key: &args.batch_key,
        steps: &sink.log.path,
        outcome,
    };
    serde_json::to_writer(&mut *out, &receipt)
        .map_err(|error| Refusal::Output(format!("batch-steps receipt: {error}")))?;
    writeln!(out).map_err(output)?;
    out.flush().map_err(output)?;
    Ok(code)
}
