//! Timing and findings for split review scopes from durable spawner records.
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

#[derive(Default)]
struct Part {
    name: Option<String>,
    families: BTreeSet<String>,
    runs: usize,
    longest_seconds: f64,
    findings: BTreeSet<(String, String)>,
}

#[derive(Default)]
struct Head {
    from: Option<f64>,
    to: Option<f64>,
    parts: BTreeMap<u64, Part>,
    shadow_high: BTreeSet<String>,
    shadow_completed: bool,
}

fn findings(record: &Value) -> Vec<(String, String)> {
    let text = pg_worker_core::review_text::record_answer(record).unwrap_or_default();
    text.lines()
        .filter_map(|line| {
            let line = line
                .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '-' | '*' | '>'));
            let line = line.strip_prefix("FINDING:").unwrap_or(line).trim_start();
            let level = ["HIGH", "MED", "LOW"].into_iter().find(|level| {
                line.strip_prefix(level)
                    .is_some_and(|s| s.starts_with(&[' ', ':', ']'][..]))
            })?;
            Some((level.into(), line.trim_end().to_owned()))
        })
        .collect()
}

fn summarize<'a>(records: impl IntoIterator<Item = &'a Value>, wanted: Option<&str>) -> Value {
    let mut heads = BTreeMap::<String, Head>::new();
    let mut seen = BTreeSet::new();
    for record in records {
        if record["role"] != "review" || record["origin_receipt"] == true {
            continue;
        }
        let Some(id) = record["run_id"].as_str() else {
            continue;
        };
        if !seen.insert(id) {
            continue;
        }
        let scope = &record["review_group"];
        let shadow = record["review_shadow_for"].as_str();
        let Some(head_id) = shadow.or_else(|| scope["head"].as_str()) else {
            continue;
        };
        if wanted.is_some_and(|head| head != head_id) {
            continue;
        }
        let head = heads.entry(head_id.into()).or_default();
        if shadow.is_some() {
            if record["status"] == "completed" {
                head.shadow_completed = true;
                head.shadow_high.extend(
                    findings(record)
                        .into_iter()
                        .filter_map(|(level, text)| (level == "HIGH").then_some(text)),
                );
            }
            continue;
        }
        let Some(index) = scope["index"].as_u64() else {
            continue;
        };
        let part = head.parts.entry(index).or_default();
        if part.name.is_none() {
            part.name = scope["name"].as_str().map(str::to_owned);
        }
        let family = record["chosen_leg"]["family"]
            .as_str()
            .or_else(|| record["served_family"].as_str());
        if let Some(family) = family {
            part.families.insert(family.into());
        }
        part.runs += 1;
        part.findings.extend(findings(record));
        if let (Some(start), Some(end)) = (record["started"].as_f64(), record["ended"].as_f64()) {
            part.longest_seconds = part.longest_seconds.max(end - start);
            head.from = Some(head.from.map_or(start, |from| from.min(start)));
            head.to = Some(head.to.map_or(end, |to| to.max(end)));
        }
    }
    json!(heads.into_iter().filter(|(_, head)| !head.parts.is_empty()).map(|(head_id, head)| {
        let families = head.parts.values().flat_map(|part| &part.families).collect::<BTreeSet<_>>();
        let split_high = head.parts.values().flat_map(|part| &part.findings)
            .filter_map(|(level, text)| (level == "HIGH").then_some(text.clone())).collect::<BTreeSet<_>>();
        let slowest = head.parts.iter().max_by(|(_, a), (_, b)| a.longest_seconds.total_cmp(&b.longest_seconds)).map(|(i, _)| i);
        let parts: Vec<_> = head.parts.iter().map(|(index, part)| {
            let mut severity = BTreeMap::new();
            for (level, _) in &part.findings {
                *severity.entry(level).or_insert(0) += 1;
            }
            json!({"part":index, "name":part.name, "families":part.families, "minutes":part.longest_seconds/60.0,
                "findings":severity, "seats_repeated":part.runs.saturating_sub(part.families.len())})
        }).collect();
        json!({"head":head_id,"families":families,"part_count":parts.len(),"parts":parts,
            "wall_minutes":head.from.zip(head.to).map(|(from,to)| (to-from)/60.0),
            "slowest_part":slowest,
            "integration_findings":head.parts.values().filter(|part| part.name.is_some())
                .flat_map(|part| &part.findings).collect::<BTreeSet<_>>().len(),
            "shadow_completed":head.shadow_completed,
            "missed_high":head.shadow_high.difference(&split_high).collect::<Vec<_>>()})
    }).collect::<Vec<_>>())
}

fn records(state: &Path) -> Result<Vec<Value>, String> {
    let listing = fs::read_dir(state.join("runs"))
        .map_err(|error| format!("review records unavailable: {error}"))?;
    Ok(listing
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let bytes = fs::read(entry.path().join("record.json")).ok()?;
            serde_json::from_slice(&bytes).ok()
        })
        .collect())
}

/// Print one JSON report for all heads in the selected spawner state or for one head.
pub(super) fn run(mut args: &[String]) -> Result<(), String> {
    let mut state = None;
    let mut head = None;
    while let [flag, value, rest @ ..] = args {
        match flag.as_str() {
            "--state" if state.is_none() => state = Some(PathBuf::from(value)),
            "--head" if head.is_none() => head = Some(value.as_str()),
            _ => return Err(format!("unknown or repeated review report option {flag}")),
        }
        args = rest;
    }
    if !args.is_empty() {
        return Err("review report option needs a value".into());
    }
    let state =
        super::resolve_state_dir(state.as_deref()).ok_or("review state directory unavailable")?;
    println!("{}", summarize(&records(&state)?, head));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_shows_wall_time_findings_and_repeat_attempts() {
        let seat = |id, start, end, text| {
            json!({"run_id":id,"role":"review","served_family":"muse",
            "started":start,"ended":end,"stdout_tail":text,"review_group":{"head":"head","index":1}})
        };
        let rows = [
            seat("one", 0, 60, "HIGH src/lib.rs:1 - broken"),
            seat("two", 60, 180, "MED src/lib.rs:2 - missing"),
        ];
        let report = summarize(&rows, None);
        assert_eq!(report[0]["wall_minutes"], 3.0);
        assert_eq!(report[0]["parts"][0]["minutes"], 2.0);
        assert_eq!(report[0]["parts"][0]["findings"]["HIGH"], 1);
        assert_eq!(report[0]["parts"][0]["seats_repeated"], 1);
    }
}
