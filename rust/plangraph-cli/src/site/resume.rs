//! `plangraph resume-digest --role ROLE`: the checks a restarted session reads first, ported
//! from the router's resume-digest Keeper and Git sections. Keeper: snapshot age (STALE past
//! `resume.stale_minutes`), items the role holds with lease state (EXPIRED), LAPSED claims
//! the card lists but the keeper does not, the project's ready list and, for routing, open
//! operator tasks. Git: per tree branch, ahead/behind the base, dirty count and commits since
//! a stamp (`resume_git`). Read-only and local; a missing source prints one note line.
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};

const WIDTH: usize = 160;
const HELD_MAX: usize = 7;
const READY_MAX: usize = 10;
pub const ROUTER: &str = "routing";

/// `build-L1-0412` -> `build-L1`; a session name listed in `aliases` (`resume.role_aliases`
/// of the site config, e.g. a legacy router session name) maps to its role.
pub fn role_of(name: &str, aliases: &BTreeMap<String, String>) -> String {
    let digits = name.bytes().rev().take_while(u8::is_ascii_digit).count();
    let base = if digits >= 4 && name[..name.len() - digits].ends_with('-') {
        &name[..name.len() - digits - 1]
    } else {
        name
    };
    aliases.get(base).map_or(base, String::as_str).to_owned()
}

pub(crate) fn cut(s: &str) -> String {
    let indent = s.len() - s.trim_start_matches(' ').len();
    let body: Vec<&str> = s.split_whitespace().collect();
    let line: String = " ".repeat(indent) + &body.join(" ");
    let line: String = line
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if line.chars().count() <= WIDTH {
        line
    } else {
        line.chars().take(WIDTH - 1).collect::<String>() + "…"
    }
}

pub fn age(secs: i64) -> String {
    let m = secs.max(0) / 60;
    if m < 60 {
        format!("{m}m")
    } else if m < 48 * 60 {
        format!("{}h{:02}m", m / 60, m % 60)
    } else {
        format!("{}d", m / 1440)
    }
}

fn time(v: &Value) -> Option<DateTime<Utc>> {
    let s = v.as_str()?;
    DateTime::parse_from_rfc3339(&s.replace('Z', "+00:00"))
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

fn prio(i: &Value) -> i64 {
    i.get("priority").and_then(Value::as_i64).unwrap_or(0)
}

fn s<'a>(i: &'a Value, k: &str) -> &'a str {
    i.get(k).and_then(Value::as_str).unwrap_or("")
}

pub struct KeeperInput<'a> {
    pub snapshot: &'a Value,
    pub generated_fallback: DateTime<Utc>,
    pub role: &'a str,
    pub project: Option<&'a str>,
    pub card: Option<&'a str>,
    pub now: DateTime<Utc>,
    pub stale_minutes: i64,
    pub aliases: &'a BTreeMap<String, String>,
}

/// Claimed keys a card lists in `- claimed: A, B (note)` lines.
pub fn card_claims(card: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in card.lines() {
        let Some(rest) = line.trim_start().strip_prefix("- claimed:") else {
            continue;
        };
        let mut plain = String::new();
        let mut depth = 0;
        for c in rest.chars() {
            match c {
                '(' => depth += 1,
                ')' if depth > 0 => depth -= 1,
                _ if depth == 0 => plain.push(c),
                _ => {}
            }
        }
        for key in plain.split(',').map(str::trim) {
            let ok = !key.is_empty()
                && key.split(':').count() <= 2
                && key.split(':').all(|p| {
                    !p.is_empty() && p.chars().all(|c| c.is_alphanumeric() || "_-".contains(c))
                });
            if ok && !out.iter().any(|k| k == key) {
                out.push(key.to_owned());
            }
        }
    }
    out
}

pub fn keeper_section(input: &KeeperInput) -> Vec<String> {
    let snap = input.snapshot;
    let items: Vec<&Value> = snap
        .get("items")
        .or(Some(snap))
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter(|i| i.get("key").and_then(Value::as_str).is_some())
                .collect()
        })
        .unwrap_or_default();
    let generated = snap
        .get("generated")
        .and_then(time)
        .unwrap_or(input.generated_fallback);
    let secs = (input.now - generated).num_seconds();
    let mins = secs.div_euclid(60);
    let mut out = vec![format!(
        "== Keeper snapshot {} old ({}){}",
        age(mins * 60),
        generated.format("%Y-%m-%dT%H:%MZ"),
        if secs > input.stale_minutes * 60 {
            " STALE"
        } else {
            ""
        }
    )];
    let mine = |name: &str| !name.is_empty() && role_of(name, input.aliases) == input.role;
    let mut held: Vec<&Value> = items
        .iter()
        .copied()
        .filter(|i| matches!(s(i, "state"), "claimed" | "in_review"))
        .filter(|i| mine(s(i, "claimed_by")) || mine(s(i, "owner")))
        .collect();
    held.sort_by(|a, b| s(b, "updated_at").cmp(s(a, "updated_at")));
    held.sort_by_key(|i| s(i, "state") != "claimed");
    out.push(format!(
        "held by {} (claimed, in_review): {}{}",
        input.role,
        held.len(),
        if held.is_empty() { " none" } else { "" }
    ));
    for i in held.iter().take(HELD_MAX) {
        let upd = i.get("updated_at").and_then(time);
        let mut row = format!(
            "  {} {} {}",
            s(i, "key"),
            s(i, "state"),
            upd.map_or("?".into(), |u| age((input.now - u).num_seconds()))
        );
        if let (Some(lease), "claimed") = (i.get("lease_until").and_then(time), s(i, "state")) {
            let state = if lease < input.now {
                "EXPIRED".into()
            } else {
                lease.format("%H:%MZ").to_string()
            };
            row += &format!(" lease {state}");
        }
        row += &format!(" p{}", prio(i));
        for (field, tag) in [("claimed_by", "cb"), ("owner", "own")] {
            if !s(i, field).is_empty() && !mine(s(i, field)) {
                row += &format!(" {tag}:{}", s(i, field));
            }
        }
        out.push(cut(&row));
    }
    if held.len() > HELD_MAX {
        out.push(format!("  +{} more held", held.len() - HELD_MAX));
    }
    let mut by_key: HashMap<&str, Vec<&Value>> = HashMap::new();
    for &i in &items {
        let key = s(i, "key");
        let short = key.split_once(':').map_or(key, |(_, k)| k);
        for form in BTreeSet::from([key, short]) {
            by_key.entry(form).or_default().push(i);
        }
    }
    for key in card_claims(input.card.unwrap_or("")) {
        let matches = by_key.get(key.as_str()).cloned().unwrap_or_default();
        if !matches
            .iter()
            .any(|m| held.iter().any(|h| std::ptr::eq(*h, *m)))
        {
            let state = matches.first().map_or("unknown", |m| match s(m, "state") {
                "" => "unknown",
                st => st,
            });
            out.push(format!(
                "LAPSED {key} state {state}: card says claimed, keeper does not; reclaim or fix the card"
            ));
        }
    }
    let project = input.project.map(str::to_owned).or_else(|| {
        let mut counts: Vec<(String, usize)> = Vec::new();
        for i in &held {
            let p = s(i, "project");
            if p.is_empty() {
                continue;
            }
            match counts.iter_mut().find(|(k, _)| k == p) {
                Some(c) => c.1 += 1,
                None => counts.push((p.to_owned(), 1)),
            }
        }
        counts.into_iter().rev().max_by_key(|c| c.1).map(|c| c.0)
    });
    match project {
        Some(project) => out.extend(ready_rows(&items, snap, &project, &mine)),
        None => out.push(format!(
            "note: no project known for {}; no ready list",
            input.role
        )),
    }
    if input.role == ROUTER {
        let mut ops: Vec<&Value> = items
            .iter()
            .copied()
            .filter(|i| s(i, "kind") == "operator_task" && s(i, "state") == "open")
            .collect();
        ops.sort_by(|a, b| s(b, "updated_at").cmp(s(a, "updated_at")));
        ops.sort_by_key(|i| -prio(i));
        out.push(format!(
            "open operator_task: {}{}",
            ops.len(),
            if ops.is_empty() { " none" } else { "" }
        ));
        for i in ops.iter().take(5) {
            out.push(cut(&format!(
                "  p{} {} {}",
                prio(i),
                s(i, "key"),
                s(i, "title")
            )));
        }
        if ops.len() > 5 {
            out.push(format!("  +{} more", ops.len() - 5));
        }
        let waiting = items
            .iter()
            .filter(|i| s(i, "state") == "open" && s(i, "wait") == "answer")
            .count();
        out.push(format!("operator answers waiting: {waiting}"));
    }
    out
}

fn ready_rows(
    items: &[&Value],
    snap: &Value,
    project: &str,
    mine: &dyn Fn(&str) -> bool,
) -> Vec<String> {
    let by_key: HashMap<&str, &Value> = items.iter().map(|i| (s(i, "key"), *i)).collect();
    let aliases = snap.get("aliases").and_then(Value::as_object);
    let done = |k: &Value| {
        let Some(k) = k.as_str() else { return false };
        let alias = aliases.and_then(|a| a.get(k)).and_then(Value::as_str);
        by_key
            .get(k)
            .or_else(|| alias.and_then(|a| by_key.get(a)))
            .is_some_and(|d| s(d, "state") == "done")
    };
    let open: Vec<&Value> = items
        .iter()
        .copied()
        .filter(|i| s(i, "project") == project && s(i, "state") == "open")
        .collect();
    // Python truthiness of the operator flags: absent, null, false, "", 0, [] and {} are false.
    let truthy = |v: Option<&Value>| match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::String(t)) => !t.is_empty(),
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    };
    let mut ready: Vec<&Value> = open
        .iter()
        .copied()
        .filter(|i| matches!(s(i, "kind"), "lane" | "gate"))
        .filter(|i| !truthy(i.get("operator")) && !truthy(i.get("waits_on_operator")))
        .filter(|i| {
            i.get("depends_on")
                .and_then(Value::as_array)
                .is_none_or(|d| d.iter().all(done))
        })
        .collect();
    let rank = |i: &Value| match s(i, "owner") {
        "" => 1,
        o if mine(o) => 0,
        _ => 2,
    };
    ready.sort_by(|a, b| (-prio(a), rank(a), s(a, "key")).cmp(&(-prio(b), rank(b), s(b, "key"))));
    let mut out = vec![if ready.is_empty() {
        format!("ready in {project}: none ({} open)", open.len())
    } else {
        format!(
            "ready in {project} (top {} of {}, {} open):",
            ready.len().min(READY_MAX),
            ready.len(),
            open.len()
        )
    }];
    for i in ready.iter().take(READY_MAX) {
        let owner = s(i, "owner");
        let tag = if !owner.is_empty() && !mine(owner) {
            format!(" own:{owner}")
        } else {
            String::new()
        };
        out.push(cut(&format!(
            "  p{} {}{tag} {}",
            prio(i),
            s(i, "key"),
            s(i, "title")
        )));
    }
    out
}
