//! Read the same tracked retirement rules in CI and in oversight.
use chrono::NaiveDate;
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    path::Path,
    process::{Command, Output},
};

const TABLE_PATH: &str = "configuration/retired.toml";
type Counts = BTreeMap<String, BTreeMap<String, usize>>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Table {
    retired: Vec<Retirement>,
}

/// The decision and date for a tracked capability, plus the paths it may still occupy.
#[derive(Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Retirement {
    pub name: String,
    pub decision: String,
    pub date: String,
    patterns: Vec<String>,
    paths: Vec<String>,
    allowed: BTreeMap<String, usize>,
}

/// A decision with matches that have persisted beyond the removal interval.
pub struct Overdue {
    pub name: String,
    pub decision: String,
    pub paths: BTreeMap<String, usize>,
}

fn git(repo: &Path, args: &[&str]) -> Result<Output, String> {
    Command::new("git")
        .current_dir(repo)
        .env("LC_ALL", "C")
        .arg("--no-replace-objects")
        .args(args)
        .output()
        .map_err(|error| error.to_string())
}

/// Read an optional tracked file without treating an unreadable revision as an empty file.
pub fn tracked(repo: &Path, revision: &str, path: &str) -> Result<Option<String>, String> {
    let entry = git(repo, &["ls-tree", revision, "--", path])?;
    if !entry.status.success() {
        return Err(format!("cannot inspect {revision}:{path}"));
    }
    if entry.stdout.is_empty() {
        return Ok(None);
    }
    let output = git(repo, &["show", &format!("{revision}:{path}")])?;
    if !output.status.success() {
        return Err(format!("cannot read {revision}:{path}"));
    }
    String::from_utf8(output.stdout)
        .map(Some)
        .map_err(|_| format!("invalid text at {revision}:{path}"))
}

fn table(repo: &Path, revision: &str) -> Result<BTreeMap<String, Retirement>, String> {
    let Some(source) = tracked(repo, revision, TABLE_PATH)? else {
        return Ok(BTreeMap::new());
    };
    let table: Table = toml::from_str(&source).map_err(|error| format!("{TABLE_PATH}: {error}"))?;
    let mut rows = BTreeMap::new();
    for row in table.retired {
        let valid_paths = |paths: &[String]| {
            paths.iter().all(|path| {
                !path.is_empty()
                    && !path.starts_with(['/', ':'])
                    && !path.split('/').any(|part| matches!(part, "." | ".." | ""))
            })
        };
        if row.name.is_empty()
            || !row
                .decision
                .strip_prefix("D-")
                .is_some_and(|id| id.parse::<u64>().is_ok())
            || row.patterns.is_empty()
            || row.patterns.iter().any(|pattern| pattern.trim().is_empty())
            || row.paths.is_empty()
            || !valid_paths(&row.paths)
            || !valid_paths(&row.allowed.keys().cloned().collect::<Vec<_>>())
            || NaiveDate::parse_from_str(&row.date, "%Y-%m-%d").is_err()
            || rows.contains_key(&row.name)
        {
            return Err(format!(
                "{TABLE_PATH}: invalid or duplicate retirement {} ({})",
                row.name, row.decision
            ));
        }
        rows.insert(row.name.clone(), row);
    }
    Ok(rows)
}

fn counts(repo: &Path, revision: &str, row: &Retirement) -> Result<Counts, String> {
    let mut args = vec![
        "grep",
        "-I",
        "-z",
        "-E",
        "--full-name",
        "--no-color",
        "--no-line-number",
        "--no-column",
    ];
    for pattern in &row.patterns {
        args.extend(["-e", pattern]);
    }
    args.extend([revision, "--"]);
    let scopes: Vec<_> = row.paths.iter().map(|p| format!(":(literal){p}")).collect();
    args.extend(scopes.iter().map(String::as_str));
    let result = git(repo, &args)?;
    if result.status.code() == Some(1) {
        return Ok(BTreeMap::new());
    }
    if !result.status.success() {
        return Err(format!(
            "cannot match retirement {} ({})",
            row.name, row.decision
        ));
    }
    let mut counts = Counts::new();
    let text = String::from_utf8(result.stdout)
        .map_err(|_| format!("invalid retirement match for {}", row.decision))?;
    let mut rest = text.as_str();
    while !rest.is_empty() {
        let (file, lines) = rest.split_once('\0').ok_or("malformed retirement path")?;
        let (_, path) = file
            .split_once(':')
            .ok_or("retirement path has no revision")?;
        let (line, remaining) = lines
            .split_once('\n')
            .ok_or("unterminated retirement match")?;
        *counts
            .entry(path.to_owned())
            .or_default()
            .entry(line.trim().to_owned())
            .or_default() += 1;
        rest = remaining;
    }
    Ok(counts)
}

/// Compare retired match lines and their path allowances on two committed revisions.
pub fn regressions(repo: &Path, base: &str, head: &str) -> Result<Vec<String>, String> {
    let previous = table(repo, base)?;
    let current = table(repo, head)?;
    let mut errors = Vec::new();
    for (name, old) in &previous {
        let Some(row) = current.get(name) else {
            errors.push(format!(
                "{TABLE_PATH}: removed retired rule {name} ({})",
                old.decision
            ));
            continue;
        };
        if (
            row.decision.as_str(),
            row.date.as_str(),
            &row.patterns,
            &row.paths,
        ) != (
            old.decision.as_str(),
            old.date.as_str(),
            &old.patterns,
            &old.paths,
        ) {
            errors.push(format!(
                "{TABLE_PATH}: changed scope or authority of {name} ({})",
                old.decision
            ));
        }
        for (path, limit) in &row.allowed {
            if *limit > old.allowed.get(path).copied().unwrap_or_default() {
                errors.push(format!(
                    "{TABLE_PATH}: raised {name} allowance for {path} ({})",
                    old.decision
                ));
            }
        }
    }
    for (name, row) in &current {
        let old = counts(repo, base, row)?;
        // A row binds new lines from the base that holds it; the change that adds the row is judged by its allowance.
        let binding = previous.contains_key(name);
        for (path, lines) in counts(repo, head, row)? {
            let count: usize = lines.values().sum();
            let budget = row.allowed.get(&path).copied().unwrap_or_default();
            let added = binding
                && lines.iter().any(|(line, count)| {
                    old.get(&path)
                        .and_then(|prior| prior.get(line))
                        .is_none_or(|prior| count > prior)
                });
            if added || count > budget {
                errors.push(format!(
                    "{path}: retired {} ({}) has {count} match(es), allowance {budget}{}",
                    row.name,
                    row.decision,
                    if added { "; new matching line" } else { "" }
                ));
            }
        }
    }
    Ok(errors)
}

/// List decisions at least seven UTC days old whose committed code still matches a rule.
pub fn overdue(repo: &Path, revision: &str, today: NaiveDate) -> Result<Vec<Overdue>, String> {
    let mut overdue = Vec::new();
    for row in table(repo, revision)?.into_values() {
        let date = NaiveDate::parse_from_str(&row.date, "%Y-%m-%d").map_err(|e| e.to_string())?;
        if (today - date).num_days() < 7 {
            continue;
        }
        let paths: BTreeMap<_, _> = counts(repo, revision, &row)?
            .into_iter()
            .map(|(path, lines)| (path, lines.values().sum()))
            .collect();
        if !paths.is_empty() {
            overdue.push(Overdue {
                name: row.name,
                decision: row.decision,
                paths,
            });
        }
    }
    Ok(overdue)
}
