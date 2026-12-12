//! Read-only keeper planning reports.
use chrono::{DateTime, SecondsFormat, Utc};
use postgres::{Client, IsolationLevel, NoTls};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

struct Item {
    project: String,
    kind: Option<String>,
    state: String,
    operator: bool,
    priority: i64,
    estimate: f64,
}

impl Item {
    fn terminal(&self) -> bool {
        matches!(self.state.as_str(), "done" | "cancelled")
    }

    fn agent(&self) -> bool {
        !self.operator
            && !matches!(
                self.kind.as_deref(),
                Some("question" | "decision" | "operator_task")
            )
    }

    fn open_lane(&self) -> bool {
        self.state == "open" && self.kind.as_deref() == Some("lane")
    }
}

type Items = BTreeMap<String, Item>;
type Edges = BTreeMap<String, BTreeSet<String>>;

fn query_result(value: Value, n: usize, unmatched: usize, unknown: usize) -> Value {
    json!({"value": value, "n": n, "unmatched": unmatched, "unknown": unknown, "gap": unknown > 0 || unmatched > 0})
}

/// Compute the ready-order priority using the keeper's sorted walk over live dependants.
fn effective_priorities<'a>(items: &'a Items, children: &'a Edges) -> BTreeMap<&'a str, i64> {
    let mut effective = BTreeMap::new();
    let live_children = |key: &str| {
        children
            .get(key)
            .into_iter()
            .flatten()
            .map(String::as_str)
            .filter(|child| !items[*child].terminal())
    };
    for (root, item) in items {
        let root = root.as_str();
        if item.terminal() || effective.contains_key(root) {
            continue;
        }
        let mut visiting = BTreeSet::from([root]);
        let mut stack = vec![(root, live_children(root))];
        while let Some((node, remaining)) = stack.last_mut() {
            if let Some(child) = remaining.find(|key| !effective.contains_key(key)) {
                // Match views.effective_priorities when the graph contains a back edge.
                if visiting.insert(child) {
                    stack.push((child, live_children(child)));
                }
            } else {
                let node = *node;
                let priority = live_children(node)
                    .filter_map(|child| effective.get(child).copied())
                    .fold(items[node].priority, i64::max);
                effective.insert(node, priority);
                visiting.remove(node);
                stack.pop();
            }
        }
    }
    effective
}

/// Report readiness in keeper order and expose the stored-priority dependency gauges.
fn keeper_flow(items: &Items, parents: &Edges, children: &Edges, unmatched: usize) -> Value {
    let mut state_counts = BTreeMap::new();
    let mut ready = vec![];
    let mut lower = vec![];
    for (key, item) in items {
        let counts = state_counts.entry(&item.project).or_insert_with(|| {
            BTreeMap::from([
                ("open", 0),
                ("claimed", 0),
                ("in_review", 0),
                ("done", 0),
                ("cancelled", 0),
            ])
        });
        *counts.entry(item.state.as_str()).or_default() += 1;
        let dependencies = parents.get(key).into_iter().flatten();
        if item.state == "open"
            && dependencies
                .clone()
                .all(|dep| items.get(dep).is_some_and(|it| it.state == "done"))
        {
            ready.push(key);
        }
        if item.open_lane() {
            lower.extend(dependencies.filter_map(|dep| {
                let prerequisite = items.get(dep)?;
                (prerequisite.open_lane() && prerequisite.priority < item.priority)
                    .then_some([key, dep])
            }));
        }
    }
    let effective = effective_priorities(items, children);
    ready.sort_by(|a, b| {
        effective[b.as_str()]
            .cmp(&effective[a.as_str()])
            .then_with(|| {
                children
                    .get(*b)
                    .map_or(0, BTreeSet::len)
                    .cmp(&children.get(*a).map_or(0, BTreeSet::len))
            })
            .then_with(|| items[*a].estimate.total_cmp(&items[*b].estimate))
            .then_with(|| a.cmp(b))
    });
    let agent: Vec<_> = ready
        .iter()
        .filter(|k| items[**k].agent())
        .copied()
        .collect();
    let lanes = agent.iter().copied().filter(|k| items[*k].open_lane());
    let top_priority = lanes.clone().map(|key| items[key].priority).max();
    let mut ties: Vec<_> = lanes
        .filter(|key| Some(items[*key].priority) == top_priority)
        .collect();
    if ties.len() < 2 {
        ties.clear();
    }
    query_result(
        json!({
            "ready": ready, "ready_count": ready.len(),
            "ready_agent": agent, "ready_agent_count": agent.len(),
            "state_counts": state_counts, "top_priority_ties": ties,
            "lower_priority_dependencies": lower
        }),
        items.len(),
        unmatched,
        0,
    )
}

fn critical_fanout(
    items: &Items,
    children: &Edges,
    activity: &BTreeMap<String, Option<DateTime<Utc>>>,
    as_of: DateTime<Utc>,
    unmatched: usize,
) -> Value {
    let mut rows = vec![];
    for (key, item) in items {
        if item.state != "open" || !children.contains_key(key) {
            continue;
        }
        let mut seen = BTreeSet::from([key]);
        let mut todo = vec![key];
        while let Some(node) = todo.pop() {
            for child in children.get(node).into_iter().flatten() {
                if seen.insert(child) {
                    todo.push(child);
                }
            }
        }
        let reach = seen.len() - 1;
        if reach > 0 {
            let idle = activity
                .get(key)
                .copied()
                .flatten()
                .filter(|time| *time <= as_of)
                .map(|time| (as_of - time).num_seconds());
            rows.push((key, reach, idle));
        }
    }
    rows.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| b.2.cmp(&a.2))
            .then_with(|| a.0.cmp(b.0))
    });
    let values: Vec<_> = rows
        .iter()
        .map(|(key, reach, idle)| json!({"key":key, "reach":reach, "idle_age_s":idle}))
        .collect();
    query_result(
        json!(values),
        rows.len(),
        unmatched,
        rows.iter().filter(|row| row.2.is_none()).count(),
    )
}

fn timestamp(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|time| time.with_timezone(&Utc))
}

/// What the event log says: the last non-heartbeat time of each key, the event counts inside
/// the window, and how many events carry no readable time.
struct EventScan {
    activity: BTreeMap<String, Option<DateTime<Utc>>>,
    counts: BTreeMap<String, usize>,
    bad_events: usize,
}

/// Rows are `(key, ts, type)` in sequence order. A heartbeat is counted but is not activity;
/// `since` filters the counts only, never the activity.
fn scan_events(
    rows: impl IntoIterator<Item = (Option<String>, String, String)>,
    as_of: DateTime<Utc>,
    since: Option<DateTime<Utc>>,
) -> EventScan {
    let mut scan = EventScan {
        activity: BTreeMap::new(),
        counts: BTreeMap::new(),
        bad_events: 0,
    };
    for (key, value, kind) in rows {
        let time = timestamp(&value);
        if kind != "heartbeat" {
            if let Some(key) = key {
                scan.activity.insert(key, time);
            }
        }
        match time {
            Some(time) if time <= as_of && since.is_none_or(|since| time >= since) => {
                *scan.counts.entry(kind).or_insert(0) += 1
            }
            None => scan.bad_events += 1,
            _ => {}
        }
    }
    scan
}

fn quote_schema(schema: &str) -> Result<String, String> {
    if schema.is_empty()
        || schema.len() > 63
        || !schema.as_bytes()[0].is_ascii_lowercase()
        || !schema
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    {
        return Err("invalid keeper schema name".into());
    }
    Ok(format!("\"{schema}\""))
}

/// Connect using the reader's local PostgreSQL DSN.
pub fn report(dsn: &str, schema: &str, since: Option<&str>) -> Result<Value, String> {
    // Refuse a bad schema or window before touching the database.
    quote_schema(schema)?;
    since
        .map(|value| timestamp(value).ok_or("invalid --since timestamp"))
        .transpose()?;
    let mut client =
        Client::connect(dsn, NoTls).map_err(|_| "cannot connect to keeper PostgreSQL")?;
    report_client(&mut client, schema, since)
}

/// Load both reports within one read-only snapshot.
pub fn report_client(
    client: &mut Client,
    schema: &str,
    since: Option<&str>,
) -> Result<Value, String> {
    let schema = quote_schema(schema)?;
    let since = since
        .map(|value| timestamp(value).ok_or("invalid --since timestamp"))
        .transpose()?;
    let mut tx = client
        .build_transaction()
        .isolation_level(IsolationLevel::RepeatableRead)
        .read_only(true)
        .start()
        .map_err(|_| "cannot begin read-only keeper transaction")?;
    let clock: String = tx.query_one("SELECT to_char(transaction_timestamp() AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')", &[])
        .map_err(|_| "cannot read keeper transaction time")?.get(0);
    let as_of = timestamp(&clock).ok_or("invalid keeper transaction time")?;
    let items: Items = tx.query(&format!("SELECT key, project, kind, state, operator, priority, estimate_h FROM {schema}.items"), &[])
        .map_err(|_| "cannot read keeper items")?.into_iter().map(|row| {
            (row.get(0), Item {
                project: row.get(1), kind: row.get(2), state: row.get(3),
                operator: row.get::<_, i64>(4) != 0, priority: row.get(5),
                estimate: row.get::<_, Option<f64>>(6).filter(|v| v.is_finite()).unwrap_or(0.0),
            })
        }).collect();
    let mut parents = Edges::new();
    let mut children = Edges::new();
    let mut unmatched = 0;
    for row in tx
        .query(&format!("SELECT src, dst FROM {schema}.edges"), &[])
        .map_err(|_| "cannot read keeper edges")?
    {
        let source: String = row.get(0);
        let target: String = row.get(1);
        let item = items.get(&source);
        let target_exists = items.contains_key(&target);
        if item.is_none() || !target_exists {
            unmatched += 1;
        }
        if target_exists && item.is_some_and(|it| !it.terminal()) {
            children
                .entry(target.clone())
                .or_default()
                .insert(source.clone());
        }
        parents.entry(source).or_default().insert(target);
    }
    let events = tx
        .query(
            &format!("SELECT key, ts, type FROM {schema}.events ORDER BY seq"),
            &[],
        )
        .map_err(|_| "cannot read keeper activity")?
        .into_iter()
        .map(|row| (row.get(0), row.get(1), row.get(2)));
    let EventScan {
        activity,
        counts,
        bad_events,
    } = scan_events(events, as_of, since);
    tx.commit().map_err(|_| "cannot finish keeper snapshot")?;
    Ok(json!({
        "as_of": as_of.to_rfc3339_opts(SecondsFormat::Micros, true),
        "q_keeper_flow": keeper_flow(&items, &parents, &children, unmatched),
        "q_critical_fanout": critical_fanout(&items, &children, &activity, as_of, unmatched),
        "event_counts": query_result(json!(counts), counts.values().sum(), 0, bad_events),
    }))
}

#[cfg(test)]
mod tests;
