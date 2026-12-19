//! The batch writer input shared by the fleet Claude launcher and native Codex.

use serde::Deserialize;
use std::{borrow::Cow, fmt::Write, path::Path};
#[path = "batch_writer_inputs.rs"]
mod inputs;
#[path = "batch_writer_run.rs"]
mod run_values;
use run_values::RunValues;

const PREFIX: &str = "PLANGRAPH-BATCH-INPUT-V1\n";
pub(crate) const RENDERED_HEADER: &str = "# Batch writer brief\n\n# Items\n";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BatchInput {
    items: Vec<Item>,
    run: RunValues,
    #[serde(default)]
    lane_override: Option<String>,
    #[serde(default)]
    required_input_manifest: inputs::Manifest,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Item {
    key: String,
    title: String,
    brief: String,
    #[serde(default)]
    required_inputs: Vec<inputs::Requirement>,
}

fn single_line(value: &str) -> bool {
    !value.trim().is_empty() && !value.chars().any(char::is_control)
}

/// Return the versioned payload, including briefs received with CRLF line endings.
fn payload(text: &str) -> Option<&str> {
    text.strip_prefix(PREFIX).or_else(|| {
        text.strip_prefix(PREFIX.trim_end_matches('\n'))?
            .strip_prefix("\r\n")
    })
}

/// Rebind a typed batch request, refusing malformed run values before mutation.
pub fn relocate_run(text: &str, worktree: &Path, status: &str) -> Result<Option<String>, String> {
    let Some(payload) = payload(text) else {
        return Ok(None);
    };
    let mut input: serde_json::Value =
        serde_json::from_str(payload).map_err(|error| error.to_string())?;
    let run = input
        .get_mut("run")
        .and_then(serde_json::Value::as_object_mut)
        .ok_or("invalid batch writer run values")?;
    run.insert("worktree".into(), serde_json::json!(worktree));
    run.insert("status_file".into(), serde_json::json!(status));
    Ok(Some(format!("{PREFIX}{input}")))
}

/// The parsed versioned batch input of `text`; none for a plain brief.
fn parse(text: &str) -> Option<Result<BatchInput, String>> {
    let payload = payload(text)?;
    Some(
        serde_json::from_str::<BatchInput>(payload)
            .map_err(|err| format!("invalid batch writer input: {err}"))
            .and_then(|input| {
                input.run.check()?;
                Ok(input)
            }),
    )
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
        inputs::check(&input.items, &input.required_input_manifest)?;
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

/// Render with the destination host from the admitted run record.
pub fn render_for_host(text: &str, checkout: &Path, host: &str) -> Result<String, String> {
    let (brief, batch) = render_input_on_host(text, checkout, host)?;
    Ok(if batch.is_some() {
        brief.into_owned()
    } else {
        format!("{brief}\n\nTEST_AND_BUILD_HOST: {host}\n")
    })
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
    let host = crate::host_policy::test_build_host();
    render_input_on_host(text, checkout, &host)
}

/// Render with the host known at launch so controller identity cannot substitute for the writer.
fn render_input_on_host<'a>(
    text: &'a str,
    checkout: &Path,
    host: &str,
) -> Result<(Cow<'a, str>, Option<BatchMetadata>), String> {
    if !pg_worker_core::fleet_series::valid_host(host) {
        return Err("invalid test and build host".into());
    }
    let Some(parsed) = parse(text) else {
        return Ok((Cow::Borrowed(text), None));
    };
    let BatchInput {
        items,
        run,
        lane_override,
        required_input_manifest,
    } = parsed?;
    check_items(&items)?;
    inputs::check(&items, &required_input_manifest)?;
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
    let mut rendered = RENDERED_HEADER.to_owned();
    for item in items {
        writeln!(
            rendered,
            "\n### {} | {}\n{}",
            item.key,
            item.title,
            item.brief.trim_end()
        )
        .unwrap();
        inputs::render(&mut rendered, &item, &required_input_manifest);
    }
    rendered.push('\n');
    run.render(&mut rendered, checkout, host)?;
    if let Some(reason) = &metadata.lane_override {
        writeln!(rendered, "LANE_OVERRIDE: {reason}").unwrap();
    }
    Ok((Cow::Owned(rendered), Some(metadata)))
}

const REQUIRED_TESTS: &str = "Required test files:";

/// Query the repository's shared cross-language test inventory using its installed selector.
pub fn named_tests(
    mut python: std::process::Command,
    tool_checkout: &Path,
    checkout: &Path,
    paths: &[&str],
) -> Result<Vec<String>, String> {
    let tool = tool_checkout.join("tools/preflight.py");
    if paths.is_empty() || !tool.is_file() {
        return Ok(Vec::new());
    }
    python
        .arg(tool)
        .arg("brief-tests")
        .arg("--root")
        .arg(checkout)
        .arg("--")
        .args(paths);
    let result =
        pg_worker_core::host_command::capture(&mut python, std::time::Duration::from_secs(30))
            .map_err(|error| error.to_string())?;
    if !result.status.success() {
        return Err(pg_worker_core::redact::redact(
            String::from_utf8_lossy(&result.stderr).trim(),
        ));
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
