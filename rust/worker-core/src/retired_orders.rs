//! Select unstarted work backed by verified operator decisions.
use chrono::DateTime;
use serde_json::Value;
use std::collections::BTreeSet;

const TWO_DAYS: i64 = 48 * 60 * 60;

/// The keeper evidence for an operator order that has not started.
pub struct Order {
    pub key: String,
    pub decision: String,
    pub ordered_at: i64,
}

/// Extract unique entries with an OPERATOR authority token from a named By column.
fn operator_decisions(text: &str) -> BTreeSet<String> {
    let mut author_column = None;
    let mut code = false;
    let mut seen = BTreeSet::new();
    let mut operator = BTreeSet::new();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with("```") || line.starts_with("~~~") {
            code = !code;
        }
        if code || !line.starts_with('|') {
            continue;
        }
        let cols: Vec<_> = line.trim_matches('|').split('|').map(str::trim).collect();
        if cols
            .get(2)
            .is_some_and(|cell| cell.eq_ignore_ascii_case("decision"))
        {
            author_column = cols.iter().position(|name| name.eq_ignore_ascii_case("by"));
            continue;
        }
        let Some(id) = cols.first().filter(|id| {
            id.strip_prefix("D-")
                .is_some_and(|number| number.parse::<u64>().is_ok())
        }) else {
            continue;
        };
        if !seen.insert(*id) {
            operator.remove(*id);
            continue;
        }
        if author_column
            .and_then(|column| cols.get(column))
            .is_some_and(|by| {
                by.split([',', '+'])
                    .any(|token| token.trim().eq_ignore_ascii_case("operator"))
            })
        {
            operator.insert((*id).to_owned());
        }
    }
    operator
}

fn evidence_time(evidence: &Value, authorities: &BTreeSet<String>) -> Option<(i64, String)> {
    let id = evidence["ref"]["id"].as_str()?;
    if evidence["kind"] != "decision"
        || !authorities.contains(id)
        || !(evidence["verified"] == true || evidence["verified"].as_i64() == Some(1))
    {
        return None;
    }
    let at = DateTime::parse_from_rfc3339(evidence["at"].as_str()?)
        .ok()?
        .timestamp();
    Some((at, id.to_owned()))
}

/// Find work with a verified operator order and no recorded start.
pub fn unstarted(snapshot: &Value, decision_log: &str, now: i64) -> Result<Vec<Order>, String> {
    let authorities = operator_decisions(decision_log);
    let items = snapshot["items"]
        .as_array()
        .ok_or("retirement snapshot has no items")?;
    let activity = snapshot["activity"]
        .as_array()
        .ok_or("retirement snapshot has no activity")?;
    let started: BTreeSet<_> = activity
        .iter()
        .filter(|entry| entry["state"] == "running")
        .filter_map(|entry| entry["key"].as_str())
        .collect();
    Ok(items
        .iter()
        .filter_map(|item| {
            let key = item["key"].as_str()?;
            if !matches!(item["state"].as_str(), Some("open" | "ready" | "claimed"))
                || started.contains(key)
                || item["run_ids"]
                    .as_object()
                    .is_some_and(|runs| !runs.is_empty())
                || item["run_ids"]
                    .as_array()
                    .is_some_and(|runs| !runs.is_empty())
            {
                return None;
            }
            let (at, id) = item["evidence"]
                .as_array()?
                .iter()
                .filter_map(|evidence| evidence_time(evidence, &authorities))
                .max()?;
            if now.saturating_sub(at) < TWO_DAYS {
                return None;
            }
            Some(Order {
                key: key.to_owned(),
                decision: id,
                ordered_at: at,
            })
        })
        .collect())
}
