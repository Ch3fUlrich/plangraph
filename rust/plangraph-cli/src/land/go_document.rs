//! GO evidence indexed by decision id for keeper document snapshots.

use regex::Regex;
use serde::Serialize;
use std::collections::{BTreeMap, HashSet};
use std::sync::LazyLock;

use super::go_statement::{full_head, pull_request, ruling};

#[derive(Serialize)]
pub(super) struct GoRow {
    statement: String,
    prefix: Option<String>,
    keys: Option<Vec<String>>,
    pr: Option<u64>,
    pr_project: Option<String>,
    head: Option<String>,
}

/// Index unique GO rulings in prose decision rows. Duplicate ids cannot bind evidence.
pub(super) fn rows(document: &str) -> BTreeMap<String, GoRow> {
    static FENCE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^ {0,3}(`{3,}|~{3,})(.*)$").unwrap());
    let mut fence: Option<(u8, usize)> = None;
    let mut seen = HashSet::new();
    let mut rows = BTreeMap::new();
    for line in document.split([
        '\n', '\r', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}', '\u{2029}',
    ]) {
        if let Some(marker) = FENCE.captures(line) {
            let kind = marker[1].as_bytes()[0];
            let width = marker[1].len();
            match fence {
                Some((open, min))
                    if kind == open && width >= min && marker[2].trim().is_empty() =>
                {
                    fence = None;
                }
                None if kind != b'`' || !marker[2].contains('`') => fence = Some((kind, width)),
                _ => {}
            }
            continue;
        }
        if fence.is_some() {
            continue;
        }
        let Some((id, cells)) = line
            .strip_prefix("| D-")
            .and_then(|row| row.split_once(" |"))
        else {
            continue;
        };
        if id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        let id = id.trim_start_matches('0');
        let id = format!("D-{}", if id.is_empty() { "0" } else { id });
        if !seen.insert(id.clone()) {
            rows.remove(&id);
            continue;
        }
        let (first, rest) = cells.split_once('|').unwrap_or((cells, ""));
        let statement = if rest.trim().is_empty() {
            first
        } else {
            rest.split('|').next().unwrap_or_default()
        };
        if let Some(row) = parse_row(statement) {
            rows.insert(id, row);
        }
    }
    rows
}

/// Extract the canonical ruling, its scope and its binding from a decision cell.
fn parse_row(cell: &str) -> Option<GoRow> {
    let cell = cell.split_whitespace().collect::<Vec<_>>().join(" ");
    let (prefix, statement) = ruling(&cell);
    let statement = statement?;
    let (pr_project, pr) = pull_request(statement).map_or((None, None), |(project, pr)| {
        (project.map(str::to_owned), Some(pr))
    });
    Some(GoRow {
        statement: statement.to_owned(),
        prefix: prefix.map(str::to_owned),
        keys: key_scope(statement),
        pr,
        pr_project,
        head: full_head(statement),
    })
}

/// Absent GO-KEYS is legacy scope. A malformed or repeated block authorizes no keys.
/// Each key must end in an alphanumeric character, as required by the GO row gate.
fn key_scope(statement: &str) -> Option<Vec<String>> {
    static MARKER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?:^|[^\w-])GO-KEYS\b").unwrap());
    static BLOCK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\s+\[([^\]]*)\](?:$|[\s;])").unwrap());
    static KEY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\A[A-Za-z0-9_.-]+:[A-Za-z0-9_.-]*[A-Za-z0-9]\z").unwrap());
    let mut markers = MARKER.find_iter(statement);
    let marker = markers.next()?;
    if markers.next().is_some() {
        return Some(Vec::new());
    }
    let Some(block) = BLOCK.captures(&statement[marker.end()..]) else {
        return Some(Vec::new());
    };
    let keys = block[1].split(',').map(str::trim);
    if keys.clone().all(|key| KEY.is_match(key)) {
        return Some(keys.map(str::to_owned).collect());
    }
    Some(Vec::new())
}

#[cfg(test)]
mod tests {
    use super::rows;

    #[test]
    fn round_two_indexes_compact_and_project_decision_rows() {
        let result = rows("| D-42 | GO #12 |\n| D-43 | project | GO #13 | OPERATOR |\n");
        assert_eq!(result.get("D-42").and_then(|row| row.pr), Some(12));
        assert_eq!(result.get("D-43").and_then(|row| row.pr), Some(13));
    }

    #[test]
    fn round_two_fences_require_the_opening_marker_and_length() {
        let result = rows(concat!(
            "````markdown\n```\n| D-21 | project | GO #21 |\n",
            "~~~\n| D-22 | project | GO #22 |\n",
            "```` trailing text\n| D-23 | project | GO #23 |\n",
            "````\n| D-24 | project | GO #24 |\n",
        ));
        assert_eq!(result.keys().collect::<Vec<_>>(), ["D-24"]);
    }
}
