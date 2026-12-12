//! The batch writer input shared by the fleet Claude launcher and native Codex.

use serde::Deserialize;
use std::{borrow::Cow, fmt::Write, path::Path};

const PREFIX: &str = "PLANGRAPH-BATCH-INPUT-V1\n";
const FAST_CHECKS_COMMAND: &str = "plangraph fast-checks --owned-worktree";
const RUN_WORD_LIMIT: usize = 150;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BatchInput {
    items: Vec<Item>,
    run: RunValues,
    #[serde(default)]
    lane_override: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Item {
    key: String,
    title: String,
    brief: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RunValues {
    name: String,
    worktree: String,
    base: String,
    writer_family: String,
    status_file: String,
    /// Older producers still send their own list; the brief names the one stamp command instead.
    #[serde(default)]
    #[allow(dead_code)]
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

fn single_line(value: &str) -> bool {
    !value.trim().is_empty() && !value.chars().any(char::is_control)
}

impl RunValues {
    /// Render the run-specific instructions within the word budget.
    fn render(self, brief: &mut String, checkout: &Path) -> Result<(), String> {
        let worktree = self.worktree.clone();
        let name = self.name.clone();
        let fields = [
            ("NAME", self.name.clone()),
            ("WORKTREE", self.worktree),
            ("BASE", self.base),
            ("WRITER_FAMILY", self.writer_family),
            ("STATUS_FILE", self.status_file),
        ];
        if fields.iter().any(|(_, value)| !single_line(value))
            || !single_line(&self.review_cmd)
            || self.review_wait_seconds == 0
            || !(1..=8).contains(&self.round_cap)
            || self.trailers.is_empty()
            || self.trailers.iter().any(|value| !single_line(value))
        {
            return Err("invalid batch writer Run values".into());
        }
        brief.push_str("# Run values\n");
        let run_start = brief.len();
        for (label, value) in fields {
            writeln!(brief, "{label}: {value}").unwrap();
        }
        // One command runs every fast check of the head and writes its receipt; a list of
        // separate commands is how a failing early batch was once read past.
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
        // The live list of the checkout, never a copy: an edit of one of these needs a router Gate-Edit D-id.
        // The real checkout of the caller is read first; `WORKTREE` may be a display value.
        // The word budget bounds the prose of the run values; the item trailers grow with the batch and
        // the gate path list is the checkout's own, so neither counts.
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

/// The parsed versioned batch input of `text`; none for a plain brief.
fn parse(text: &str) -> Option<Result<BatchInput, String>> {
    let payload = text.strip_prefix(PREFIX).or_else(|| {
        text.strip_prefix(PREFIX.trim_end_matches('\n'))?
            .strip_prefix("\r\n")
    })?;
    Some(serde_json::from_str(payload).map_err(|err| format!("invalid batch writer input: {err}")))
}

/// The members of a batch input, checked once for the renderer and for admission: at least one,
/// each a one-line key, title and brief, and each key exactly an item key as run records keep
/// it, so the key the writer reads in its heading is the key that was admitted.
fn check_items(items: &[Item]) -> Result<(), String> {
    if items.is_empty() {
        return Err("batch writer input requires at least one item".into());
    }
    for item in items {
        if !single_line(&item.key) || !single_line(&item.title) || item.brief.trim().is_empty() {
            return Err("batch writer input requires an item key, title and brief".into());
        }
        ensure_expanded(&item.brief)?;
        if !crate::lane_guard::valid_key(&item.key) {
            return Err(format!(
                "batch writer input item key is not a valid item key: {:?}",
                item.key
            ));
        }
        if let Some(problem) = item_content_problem(&item.brief) {
            return Err(format!("batch writer input item {} {problem}", item.key));
        }
    }
    Ok(())
}

/// Reject sections with no body and Keeper's cut marker in prose. Fenced and indented
/// examples can contain heading syntax or show the marker itself.
fn item_content_problem(brief: &str) -> Option<&'static str> {
    let mut fence = None;
    let mut heading_depth = None;
    for raw in brief.lines().filter(|line| !line.trim().is_empty()) {
        let line = raw.trim_start_matches(' ');
        let indented = raw.len() - line.len() >= 4 || line.starts_with('\t');
        let sigil = line.as_bytes().first().copied().unwrap_or_default();
        let width = line.bytes().take_while(|&byte| byte == sigil).count();
        if let Some((delimiter, minimum)) = fence {
            if !indented
                && sigil == delimiter
                && width >= minimum
                && line[width..].trim().is_empty()
            {
                fence = None;
            }
            continue;
        }
        if !indented && matches!(sigil, b'~' | b'`') && width >= 3 {
            fence = Some((sigil, width));
            heading_depth = None;
            continue;
        }
        if !indented
            && line
                .trim_end()
                .rsplit_once(" …[+")
                .and_then(|(_, tail)| tail.strip_suffix(" chars]"))
                .is_some_and(|count| !count.is_empty() && count.bytes().all(|b| b.is_ascii_digit()))
        {
            return Some("contains truncated text");
        }
        if !indented && sigil == b'#' && width <= 6 {
            let title = &line[width..];
            if title.is_empty() || title.starts_with([' ', '\t']) {
                if title.trim_matches([' ', '\t', '#']).is_empty()
                    || heading_depth.is_some_and(|previous| previous >= width)
                {
                    return Some("has an empty heading");
                }
                heading_depth = Some(width);
                continue;
            }
        }
        heading_depth = None;
    }
    heading_depth.map(|_| "has an empty heading")
}

/// Reject a context field still carrying its own template token. Source excerpts can contain code.
pub fn ensure_expanded(brief: &str) -> Result<(), String> {
    let template = include_str!("../../../src/plangraph/review/review_brief.md");
    for (label, token) in template.lines().filter_map(|line| line.split_once(": $")) {
        for line in brief.lines().map(str::trim) {
            if let Some(value) = line
                .strip_prefix(label)
                .and_then(|line| line.strip_prefix(':'))
            {
                let value = value.trim();
                if value.strip_prefix('$') == Some(token)
                    || value
                        .strip_prefix("${")
                        .and_then(|value| value.strip_suffix('}'))
                        == Some(token)
                {
                    return Err(format!("unexpanded review context field: {label}"));
                }
            }
        }
    }
    Ok(())
}

/// The item keys a versioned batch input assigns, in its own `items[].key` order: its typed
/// membership, which no heading inside an item body can extend. A malformed member refuses the
/// whole input. None for a plain brief.
pub fn typed_keys(text: &str) -> Option<Result<Vec<String>, String>> {
    Some(parse(text)?.and_then(|input| {
        check_items(&input.items)?;
        Ok(input.items.into_iter().map(|item| item.key).collect())
    }))
}

/// Render a versioned batch input for the checkout of the current directory.
pub fn render(text: &str) -> Result<Cow<'_, str>, String> {
    render_in(text, &std::env::current_dir().unwrap_or_default())
}

/// Render a versioned batch input in the prompt transport. Plain briefs pass through. `checkout`
/// is the writer's real checkout, where the live gate path list is read.
pub fn render_in<'a>(text: &'a str, checkout: &Path) -> Result<Cow<'a, str>, String> {
    render_input(text, checkout).map(|(brief, _)| brief)
}

/// Launch metadata from the typed input, independently of rendered item prose.
pub(crate) struct BatchMetadata {
    pub base: String,
    pub item_keys: Vec<String>,
    pub lane_override: Option<String>,
}

/// Render the input once in the destination checkout and retain its typed fields.
pub(crate) fn render_input<'a>(
    text: &'a str,
    checkout: &Path,
) -> Result<(Cow<'a, str>, Option<BatchMetadata>), String> {
    let Some(parsed) = parse(text) else {
        return Ok((Cow::Borrowed(text), None));
    };
    let BatchInput {
        items,
        run,
        lane_override,
    } = parsed?;
    check_items(&items)?;
    let lane_override = lane_override.map(|reason| reason.trim().to_owned());
    if lane_override
        .as_deref()
        .is_some_and(|reason| !single_line(reason))
    {
        return Err("lane_override requires a nonblank single-line reason".into());
    }
    let metadata = BatchMetadata {
        base: run.base.clone(),
        item_keys: items.iter().map(|item| item.key.clone()).collect(),
        lane_override,
    };
    let mut rendered = "# Batch writer brief\n\n# Items\n".to_owned();
    for item in items {
        writeln!(
            rendered,
            "\n### {} | {}\n{}",
            item.key,
            item.title,
            item.brief.trim_end()
        )
        .unwrap();
    }
    rendered.push('\n');
    run.render(&mut rendered, checkout)?;
    if let Some(reason) = &metadata.lane_override {
        writeln!(rendered, "LANE_OVERRIDE: {reason}").unwrap();
    }
    Ok((Cow::Owned(rendered), Some(metadata)))
}

const REQUIRED_TESTS: &str = "Required test files:";

/// Query the repository's shared cross-language test inventory using its installed selector.
pub fn named_tests(
    tool_checkout: &Path,
    checkout: &Path,
    paths: &[&str],
) -> Result<Vec<String>, String> {
    let tool = tool_checkout.join("tools/preflight.py");
    if paths.is_empty() || !tool.is_file() {
        return Ok(Vec::new());
    }
    let result = pg_worker_core::writer_families::python_command(Some(tool_checkout))
        .arg(tool)
        .arg("brief-tests")
        .arg("--root")
        .arg(checkout)
        .arg("--")
        .args(paths)
        .current_dir(tool_checkout)
        .output()
        .map_err(|error| error.to_string())?;
    if !result.status.success() {
        return Err(String::from_utf8_lossy(&result.stderr).trim().to_owned());
    }
    serde_json::from_slice(&result.stdout)
        .map_err(|error| format!("invalid required test list: {error}"))
}

/// Validate the explicit list in a brief, or supply it when rendering a generated brief.
pub fn include_required_tests(brief: &mut String, required: &[String]) -> Result<(), String> {
    if let Some((_, body)) = brief.split_once(&format!("\n{REQUIRED_TESTS}\n")) {
        let provided = body
            .lines()
            .map_while(|line| line.strip_prefix("- "))
            .collect::<std::collections::BTreeSet<_>>();
        let missing = required
            .iter()
            .map(String::as_str)
            .filter(|path| !provided.contains(path))
            .collect::<Vec<_>>();
        if !missing.is_empty() {
            return Err(format!(
                "missing required test files: {}",
                missing.join(", ")
            ));
        }
    } else if !required.is_empty() {
        writeln!(brief, "\n{REQUIRED_TESTS}").unwrap();
        for path in required {
            writeln!(brief, "- {path}").unwrap();
        }
    }
    Ok(())
}

/// Whether the rendered writer brief carries a complete explicit inventory to revalidate.
pub fn has_test_inventory(brief: &str) -> bool {
    brief.lines().any(|line| line == REQUIRED_TESTS)
}

#[cfg(test)]
#[path = "batch_writer_brief_tests.rs"]
mod tests;
