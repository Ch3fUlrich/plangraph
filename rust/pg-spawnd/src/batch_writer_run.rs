//! Run-specific instructions for the versioned batch writer brief.

use super::single_line;
use serde::Deserialize;
use std::{fmt::Write, path::Path};

const FAST_CHECKS_COMMAND: &str = "plangraph fast-checks --owned-worktree";
const RUN_WORD_LIMIT: usize = 150;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RunValues {
    name: String,
    worktree: String,
    pub(super) base: String,
    writer_family: String,
    status_file: String,
    /// Older producers still send their own list; the brief names the one stamp command instead.
    #[serde(default)]
    fast_checks: Vec<String>,
    /// The writer pushes `lane/<NAME>` with its receipt once per round, on the stamped final
    /// head; a producer whose host pushes the accepted head itself (the feeder) sets this to
    /// `false`.
    #[serde(default = "push_by_default")]
    push: bool,
    review_cmd: String,
    review_wait_seconds: u64,
    round_cap: u8,
    trailers: Vec<String>,
}

fn push_by_default() -> bool {
    true
}

impl RunValues {
    /// Refuse contradictory legacy controls before rendering the canonical check command.
    fn check_controls(&self) -> Result<(), String> {
        let review = self.review_cmd.trim();
        let tokens: Vec<_> = review.split_ascii_whitespace().collect();
        let mixed_ownership = review
            .strip_prefix("REVIEW: orchestrator")
            .map(str::trim_start)
            .is_some_and(|tail| tail.starts_with(['&', '|', ';']));
        let rule = if mixed_ownership {
            "review ownership"
        } else if tokens.first() == Some(&"git")
            && tokens.contains(&"reset")
            && tokens.contains(&"--hard")
        {
            "review command"
        } else if self.fast_checks.iter().any(|command| {
            let words: Vec<_> = command.split_ascii_whitespace().collect();
            matches!(
                words.as_slice(),
                ["cargo", "test"] | ["pytest"] | ["python3", "-m", "pytest"]
            ) || words.starts_with(&["cargo", "test"]) && words.contains(&"--workspace")
        }) {
            "affected checks"
        } else {
            return Ok(());
        };
        Err(format!("batch writer Run values contradict {rule}"))
    }

    /// Reject malformed run fields before admission or rendering.
    pub(super) fn check(&self) -> Result<(), String> {
        if [
            &self.name,
            &self.worktree,
            &self.base,
            &self.writer_family,
            &self.status_file,
            &self.review_cmd,
        ]
        .iter()
        .any(|value| !single_line(value))
            || self.review_wait_seconds == 0
            || !(1..=8).contains(&self.round_cap)
            || self.trailers.is_empty()
            || self.trailers.iter().any(|value| !single_line(value))
        {
            return Err("invalid batch writer Run values".into());
        }
        if self.trailers.iter().any(|trailer| !commit_trailer(trailer)) {
            return Err("invalid batch writer trailer: use commit trailer fields only".into());
        }
        self.check_controls()
    }

    /// Render the run-specific instructions within the word budget.
    pub(super) fn render(
        self,
        brief: &mut String,
        checkout: &Path,
        host: &str,
    ) -> Result<(), String> {
        let worktree = self.worktree.clone();
        let name = self.name.clone();
        let fields = [
            ("NAME", self.name.clone()),
            ("WORKTREE", self.worktree),
            ("BASE", self.base),
            ("WRITER_FAMILY", self.writer_family),
            ("TEST_AND_BUILD_HOST", host.to_owned()),
            ("STATUS_FILE", self.status_file),
        ];
        brief.push_str("# Run values\n");
        let run_start = brief.len();
        for (label, value) in fields {
            writeln!(brief, "{label}: {value}").unwrap();
        }
        writeln!(brief, "FAST_CHECKS: {FAST_CHECKS_COMMAND}").unwrap();
        if self.push {
            let target = format!("refs/heads/lane/{}", name.replace('\'', "'\"'\"'"));
            writeln!(
                brief,
                "PUSH: plangraph fast-checks --push-lane \"$(git rev-parse HEAD)\" '{target}'"
            )
            .unwrap();
        }
        writeln!(
            brief,
            "REVIEW_CMD: {}\nREVIEW_WAIT_SECONDS: {}\nROUND_CAP: {}\nTrailers:",
            self.review_cmd, self.review_wait_seconds, self.round_cap
        )
        .unwrap();
        for trailer in self.trailers {
            writeln!(brief, "{trailer}").unwrap();
        }
        // Read gate paths from the checkout and omit them and item trailers from the word count.
        let words = brief[run_start..]
            .lines()
            .filter(|line| !line.starts_with("Plan-Item:"))
            .map(|line| line.split_whitespace().count())
            .sum::<usize>();
        let paths = match crate::brief_gate_paths::read(&checkout.to_string_lossy())? {
            Some(paths) => Some(paths),
            None => crate::brief_gate_paths::read(&worktree)?,
        };
        if let Some(paths) = paths {
            writeln!(
                brief,
                "GATE_PATHS (do not edit; a Gate-Edit D-id is required): {}",
                paths.join(" ")
            )
            .unwrap();
        }
        if words > RUN_WORD_LIMIT {
            return Err(format!(
                "batch writer Run values must contain at most {RUN_WORD_LIMIT} words (got {words})"
            ));
        }
        Ok(())
    }
}

/// Recognize commit metadata and reserve the labels used to direct a writer run.
fn commit_trailer(trailer: &str) -> bool {
    let Some((label, value)) = trailer.split_once(": ") else {
        return false;
    };
    let label = label.to_ascii_uppercase();
    !label.is_empty()
        && label
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        && !value.trim().is_empty()
        && !matches!(
            label.as_str(),
            "NAME"
                | "WORKTREE"
                | "BASE"
                | "PUSH"
                | "REVIEW"
                | "TRAILERS"
                | "CHECKS"
                | "WRITER-FAMILY"
                | "TEST-AND-BUILD-HOST"
                | "STATUS-FILE"
                | "FAST-CHECKS"
                | "REVIEW-CMD"
                | "REVIEW-WAIT-SECONDS"
                | "ROUND-CAP"
                | "GATE-PATHS"
                | "FIX-ROUND"
                | "KEEPER-LOOKUP"
                | "LANE-OVERRIDE"
        )
}
