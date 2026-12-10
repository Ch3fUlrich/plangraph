//! The GO row of a landed train: its decision id, cell, table row and changelog line, and where
//! they go in the router data repository.
use regex::Regex;
use serde_json::{json, Value};

pub const DECISIONS_LOG: &str = "router/docs/decisions-log.md";
pub const CHANGELOG: &str = "router/CHANGELOG.md";

/// What the GO row states about one landed train.
pub struct Go<'a> {
    pub pr: u64,
    pub head: &'a str,
    pub merge: &'a str,
    pub ci_run: u64,
    pub keys: &'a [String],
    /// Extra facts inside the CI parenthesis (rollout, schema), after `green; `.
    pub note: Option<&'a str>,
    /// Raised keeper schema version (`MIGRATION <version>`), when this train raises `schema_pg.py`.
    pub migration: Option<u32>,
    /// Who wrote and gave the row; ends the cell.
    pub by: &'a str,
    /// UTC `HH:MM` of the writing.
    pub time: &'a str,
}

/// One more than the highest `D-<n>` in any of `texts`.
pub fn next_decision(texts: &[&str]) -> u64 {
    let id = Regex::new(r"\bD-(\d+)\b").expect("static regex");
    texts
        .iter()
        .flat_map(|text| id.captures_iter(text))
        .filter_map(|c| c[1].parse::<u64>().ok())
        .max()
        .unwrap_or(0)
        + 1
}

/// Free text that goes into the row: one line, no table bar, no second key block or verdict.
pub fn plain_text(label: &str, text: &str) -> Result<(), String> {
    if text.contains(['|', '\n', '\r']) || text.contains("GO-KEYS") || text.contains("NO GO") {
        return Err(format!(
            "{label} must be one line without '|', GO-KEYS or NO GO"
        ));
    }
    Ok(())
}

/// The decision cell in the form `go-row check` reads.
pub fn go_cell(go: &Go) -> String {
    let note = go.note.map(|n| format!("; {n}")).unwrap_or_default();
    let migration = go
        .migration
        .map(|v| format!("; MIGRATION {v};"))
        .unwrap_or_default();
    format!(
        "({}Z, date -u) GO #{} GO-HEAD {} merged as {} (CI {} green{note}){migration} GO-KEYS [{}] {}.",
        go.time,
        go.pr,
        go.head,
        go.merge,
        go.ci_run,
        go.keys.join(","),
        go.by.trim_end_matches('.')
    )
}

pub fn table_row(decision: u64, project: &str, cell: &str) -> String {
    format!("| D-{decision} | {project} | {cell} |")
}

pub fn changelog_line(decision: u64, project: &str, go: &Go) -> String {
    let short = |sha: &str| sha.chars().take(9).collect::<String>();
    let keys = go.keys.len();
    format!(
        "- D-{decision}: GO row for {project} PR #{} (merge {}, head {}, CI run {} green), {}; go-row check accept; {keys} key{}.",
        go.pr,
        short(go.merge),
        short(go.head),
        go.ci_run,
        go.by.trim_end_matches('.'),
        if keys == 1 { "" } else { "s" }
    )
}

/// The decisions log with `row` as the newest entry: right below the first table's separator.
pub fn insert_row(log: &str, row: &str) -> Result<String, String> {
    insert_at(log, row, |line| line.starts_with("|---"), true)
        .ok_or_else(|| format!("{DECISIONS_LOG} has no decision table"))
}

/// The changelog with `line` as the newest entry: above the first `- ` entry.
pub fn insert_changelog(text: &str, line: &str) -> Result<String, String> {
    insert_at(text, line, |l| l.starts_with("- "), false)
        .ok_or_else(|| format!("{CHANGELOG} has no entry to put the line above"))
}

fn insert_at(text: &str, new: &str, at: impl Fn(&str) -> bool, after: bool) -> Option<String> {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let index = lines.iter().position(|line| at(line))? + usize::from(after);
    let mut out = String::with_capacity(text.len() + new.len() + 1);
    lines[..index].iter().for_each(|line| out.push_str(line));
    out.push_str(new);
    out.push('\n');
    lines[index..].iter().for_each(|line| out.push_str(line));
    Some(out)
}

/// `host=H,unit=U[,is_active=active|installed]` as the `--ref` object of a deploy evidence row.
pub fn deploy_ref(spec: &str) -> Result<Value, String> {
    let (mut host, mut unit, mut active) = (None, None, "active".to_string());
    for field in spec.split(',') {
        match field.split_once('=') {
            Some(("host", v)) if !v.is_empty() => host = Some(v.to_owned()),
            Some(("unit", v)) if !v.is_empty() => unit = Some(v.to_owned()),
            Some(("is_active", v)) if matches!(v, "active" | "installed") => active = v.to_owned(),
            _ => {
                return Err(format!(
                    "--deploy {spec:?}: expected host=H,unit=U[,is_active=active|installed]"
                ))
            }
        }
    }
    match (host, unit) {
        (Some(host), Some(unit)) => Ok(json!({"host": host, "unit": unit, "is_active": active})),
        _ => Err(format!("--deploy {spec:?} needs host= and unit=")),
    }
}
