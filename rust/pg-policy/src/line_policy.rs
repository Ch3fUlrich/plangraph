//! Check changed lines per commit, starting when the line policy entered the history.
use super::{blocked_suffix, git, matches};
use regex::Regex;
use std::path::Path;

const INSTALL_PATH: &str = "rust/pg-policy/src/line_policy.rs";

struct Edit<'a> {
    path: &'a str,
    added: Option<u64>,
    deleted: Option<u64>,
}

impl Edit<'_> {
    /// Python has a separate rule for declared ports and operator trailers.
    fn python(&self) -> bool {
        Path::new(self.path)
            .extension()
            .is_some_and(|suffix| suffix.eq_ignore_ascii_case("py"))
    }
}

/// Find the introduction of the policy in the proposed history, including through merges.
fn installation(revision: &str) -> Result<Option<String>, String> {
    Ok(git(&[
        "log",
        "--reverse",
        "--topo-order",
        "--full-history",
        "--diff-filter=A",
        "--format=%H",
        revision,
        "--",
        INSTALL_PATH,
    ])?
    .lines()
    .next()
    .map(str::to_owned))
}

/// Compare ordinary commits to their parent and two-parent merges to Git's automatic merge.
fn diff(commit: &str, parents: usize, format: &str, paths: &[&str]) -> Result<String, String> {
    let mut args = vec![
        "show",
        "--format=",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--no-renames",
        format,
    ];
    if parents == 2 {
        args.push("--remerge-diff");
    } else if parents > 2 {
        args.push("--diff-merges=first-parent");
    }
    if format == "--numstat" {
        args.push("-z");
    } else {
        args.push("--unified=0");
    }
    args.extend([commit, "--"]);
    args.extend(paths);
    git(&args)
}

/// Read machine-delimited numstat records, preserving tabs and newlines in paths.
fn edits(stats: &str) -> Result<Vec<Edit<'_>>, String> {
    let mut edits = Vec::new();
    let count = |field: &str| -> Result<Option<u64>, String> {
        if field == "-" {
            return Ok(None);
        }
        field
            .parse()
            .map(Some)
            .map_err(|_| "bad numstat count".into())
    };
    for row in stats.split_terminator('\0') {
        let mut fields = row.splitn(3, '\t');
        let (Some(added), Some(deleted), Some(path)) =
            (fields.next(), fields.next(), fields.next())
        else {
            return Err("malformed numstat record".into());
        };
        if blocked_suffix(path) {
            edits.push(Edit {
                path,
                added: count(added)?,
                deleted: count(deleted)?,
            });
        }
    }
    Ok(edits)
}

/// Match the single replacement line to a literal call to the declared Rust subcommand.
fn rust_call(line: &str, capability: &str) -> bool {
    if !capability
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return false;
    }
    let literal = r#"(?:"[^"\\]*"|'[^'\\]*')"#;
    let pattern = format!(
        r#"^(?:return\s+)?subprocess\.run\(\s*\[\s*(?:"plangraph"|'plangraph')\s*,\s*(?:"{capability}"|'{capability}')(?:\s*,\s*{literal})*\s*,?\s*\](?:\s*,\s*check\s*=\s*True)?\s*\)$"#
    );
    Regex::new(&pattern).is_ok_and(|pattern| pattern.is_match(line.trim()))
}

/// Verify a port removes Python and contributes exactly one literal Rust invocation.
fn port(
    commit: &str,
    parents: usize,
    edits: &[Edit<'_>],
    capability: &str,
) -> Result<bool, String> {
    let mut added = 0_u64;
    let mut deleted = 0_u64;
    let mut changed = None;
    for edit in edits.iter().filter(|edit| edit.python()) {
        let (Some(a), Some(d)) = (edit.added, edit.deleted) else {
            return Ok(false);
        };
        added = added.saturating_add(a);
        deleted = deleted.saturating_add(d);
        if a > 0 {
            changed = Some(edit.path);
        }
    }
    let Some(path) = changed.filter(|_| added == 1 && deleted > added) else {
        return Ok(false);
    };
    let patch = diff(commit, parents, "--patch", &[&format!(":(literal){path}")])?;
    let mut additions = patch
        .lines()
        .skip_while(|line| !line.starts_with("@@ "))
        .filter_map(|line| line.strip_prefix('+'));
    Ok(additions
        .next()
        .is_some_and(|line| rust_call(line, capability))
        && additions.next().is_none())
}

/// Evaluate operator approvals and port declarations carried by this exact commit.
fn python_authorized(
    commit: &str,
    parents: usize,
    edits: &[Edit<'_>],
    operators: &[&str],
) -> Result<bool, String> {
    let values = git(&[
        "show",
        "-s",
        "--format=%(trailers:key=Python-Edit,valueonly,unfold)",
        commit,
    ])?;
    for value in values.lines() {
        let Some((authority, reason)) = value.trim().split_once(' ') else {
            continue;
        };
        let reason = reason.trim();
        if !reason.is_empty() && operators.contains(&authority) {
            return Ok(true);
        }
        if authority == "port"
            && !reason.is_empty()
            && !reason.contains(char::is_whitespace)
            && port(commit, parents, edits, reason)?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Reject newly added lines in blocked source, using only approvals from the selected base.
pub(super) fn check(
    base: &str,
    head: &str,
    operators: &[&str],
    operator_patterns: &[&str],
) -> Result<Vec<String>, String> {
    // The gate binds from the base that holds it; the train that installs it is not judged by it.
    let Some(installed) = installation(base)? else {
        return Ok(Vec::new());
    };
    let ancestry = git(&["rev-list", "--parents", "-n", "1", &installed])?;
    let range = format!("{base}..{head}");
    let excluded: Vec<_> = ancestry
        .split_whitespace()
        .skip(1)
        .map(|parent| format!("^{parent}"))
        .collect();
    let mut args = vec!["rev-list", "--reverse", "--topo-order", "--parents", &range];
    args.extend(excluded.iter().map(String::as_str));
    let mut errors = Vec::new();
    for row in git(&args)?.lines() {
        let mut words = row.split_whitespace();
        let commit = words.next().ok_or("missing revision in checked history")?;
        let parents = words.count();
        let stats = diff(commit, parents, "--numstat", &[])?;
        let mut edits = edits(&stats)?;
        for edit in &mut edits {
            // Numstat writes "-" for both counts on binary paths, including deletions.
            if edit.added.is_none()
                && git(&[
                    "ls-tree",
                    "--name-only",
                    commit,
                    "--",
                    &format!(":(literal){}", edit.path),
                ])?
                .is_empty()
            {
                edit.added = Some(0);
                edit.deleted = Some(0);
            }
        }
        let python_added = edits
            .iter()
            .any(|edit| edit.python() && edit.added != Some(0));
        let approved = python_added && python_authorized(commit, parents, &edits, operators)?;
        for edit in edits {
            if edit.added == Some(0) {
                continue;
            }
            if edit.python() {
                if !approved {
                    errors.push(format!(
                        "FAIL {} in {commit}: Python lines are frozen (D-7207). Port the change to Rust or cite a base OPERATOR decision in Python-Edit.",
                        edit.path
                    ));
                }
            } else if !matches!((edit.added, edit.deleted), (Some(a), Some(d)) if d > a)
                && !operator_patterns
                    .iter()
                    .any(|pattern| matches(edit.path, pattern))
            {
                errors.push(format!(
                    "FAIL {} in {commit}: new code must be Rust (D-4691). Remove more lines than this edit adds or use a base OPERATOR allowlist decision.",
                    edit.path
                ));
            }
        }
    }
    Ok(errors)
}
