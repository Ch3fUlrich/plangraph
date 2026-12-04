//! Test support for replaying the B15 attended priority scenario from frozen rows.
#[cfg(test)]
mod admission_tests;
mod selection;

use super::scope;
use plangraph_cli::feeder::Run;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

// This is A44's aggregate scenario target. Host admission uses the feeder's per-host policy.
const B15_SCENARIO_WRITER_TARGET: usize = 8;
const HIGH_PRIORITY: u8 = 9;

#[derive(Deserialize)]
struct Snapshot {
    sample_id: String,
    as_of: u64,
    quota_available: bool,
    hosts: Vec<String>,
    runs: Vec<SavedRun>,
    items: Vec<Item>,
    ready: Vec<String>,
    batches: Vec<Batch>,
    #[serde(default)]
    compile_admission: Vec<CompileAdmission>,
}

#[derive(Deserialize)]
struct SavedRun {
    #[serde(flatten)]
    run: Run,
    #[serde(default)]
    lane_card: Value,
}

#[derive(Deserialize, Serialize)]
struct Item {
    key: String,
    priority: u8,
    effective_priority: Option<u8>,
    state: String,
    #[serde(default)]
    depends_on: Vec<String>,
    #[serde(default)]
    files: Vec<String>,
    #[serde(flatten)]
    metadata: BTreeMap<String, Value>,
}

impl Item {
    fn effective(&self) -> u8 {
        self.effective_priority.unwrap_or(self.priority)
    }
}

#[derive(Deserialize)]
struct Batch {
    id: String,
    item_keys: Vec<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Disposition {
    Admitted,
    Pending,
    Refused,
}

#[derive(Deserialize, Serialize)]
struct CompileAdmission {
    head: String,
    command: String,
    disposition: Disposition,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

fn compile_admission(rows: &[CompileAdmission]) -> Result<Vec<&CompileAdmission>, String> {
    let mut entries = BTreeMap::new();
    for row in rows {
        if row.head.len() != 40
            || !row.head.bytes().all(|b| b.is_ascii_hexdigit())
            || row.command.trim().is_empty()
        {
            return Err("compile admission requires a full head and exact command".into());
        }
        if entries.insert((&row.head, &row.command), row).is_some() {
            return Err(format!(
                "duplicate compile admission for {} {}",
                row.head, row.command
            ));
        }
    }
    Ok(entries.into_values().collect())
}

type Items<'a> = BTreeMap<&'a str, &'a Item>;
type Owners<'a> = BTreeMap<&'a str, &'a str>;
type SavedBatchOrder<'a> = BTreeMap<(Reverse<u8>, &'a String), &'a Batch>;

fn valid_key(key: &str) -> bool {
    key.split_once(':')
        .is_some_and(|(project, item)| !project.is_empty() && !item.is_empty())
        && !key.chars().any(char::is_whitespace)
}

fn index_items(rows: &[Item]) -> Result<Items<'_>, String> {
    let mut items = BTreeMap::new();
    for item in rows {
        if !valid_key(&item.key)
            || item.state.trim().is_empty()
            || item.priority > 10
            || item.effective() > 10
        {
            return Err(format!("invalid saved keeper row {}", item.key));
        }
        if items.insert(item.key.as_str(), item).is_some() {
            return Err(format!("duplicate saved keeper row {}", item.key));
        }
    }
    Ok(items)
}

fn claim<'a>(
    items: &Items<'a>,
    owners: &mut Owners<'a>,
    key: &'a str,
    owner: &'a str,
    allow_missing: bool,
) -> Result<(), String> {
    if !(items.contains_key(key) || allow_missing && valid_key(key)) {
        return Err(format!("unknown saved keeper key {key} claimed by {owner}"));
    }
    if let Some(previous) = owners.insert(key, owner) {
        return Err(format!(
            "duplicate ownership for {key}: {previous}, {owner}"
        ));
    }
    Ok(())
}

fn valid_scope(files: &[String]) -> bool {
    !files.is_empty() && files.iter().all(|p| scope::normalized(p).is_some())
}

fn scope_conflict(files: &[String], held: &[&str]) -> bool {
    files
        .iter()
        .any(|file| held.iter().any(|held| scope::overlaps(file, held)))
}

#[derive(Default, Serialize)]
struct HighPriorityCounts {
    #[serde(rename = "9")]
    p9: usize,
    #[serde(rename = "10")]
    p10: usize,
}

impl HighPriorityCounts {
    fn record(&mut self, priority: u8) {
        match priority {
            9 => self.p9 += 1,
            10 => self.p10 += 1,
            _ => {}
        }
    }
}

#[derive(Default)]
struct HostWriters {
    total: usize,
    by_priority: HighPriorityCounts,
}

#[derive(Default)]
struct Writers<'a> {
    busy_by_host: BTreeMap<&'a str, HostWriters>,
    owners: Owners<'a>,
    held: Vec<&'a str>,
}

fn saved_writers<'a>(snapshot: &'a Snapshot, items: &Items<'a>) -> Result<Writers<'a>, String> {
    let mut writers = Writers {
        busy_by_host: snapshot
            .hosts
            .iter()
            .map(|host| (host.as_str(), HostWriters::default()))
            .collect(),
        ..Writers::default()
    };
    let mut ids = BTreeSet::new();
    for SavedRun { run, lane_card } in snapshot.runs.iter().filter(|row| row.run.writer()) {
        if run.run_id.trim().is_empty() || run.host.trim().is_empty() || !ids.insert(&run.run_id) {
            return Err(format!("invalid or duplicate saved writer {}", run.run_id));
        }
        let mut highest_priority = 0;
        for key in std::iter::once(&run.item_key)
            .chain(&run.item_keys)
            .filter(|key| !key.is_empty())
            .collect::<BTreeSet<_>>()
        {
            // A hand lane can retain claims after their keeper rows leave the snapshot.
            claim(
                items,
                &mut writers.owners,
                key,
                &run.run_id,
                *lane_card == true,
            )?;
            if let Some(item) = items.get(key.as_str()) {
                highest_priority = highest_priority.max(item.effective());
            }
        }
        // Empty scopes add no file reservations. The shared overlap check treats invalid
        // recorded paths as conflicts, which still lets the receipt account for the writer.
        writers.held.extend(run.files.iter().map(String::as_str));
        let busy = writers.busy_by_host.entry(&run.host).or_default();
        busy.total += 1;
        // A multi-item writer occupies one slot at its highest known effective priority.
        busy.by_priority.record(highest_priority);
    }
    Ok(writers)
}

fn pending_dependency(item: &Item, items: &Items<'_>) -> bool {
    item.depends_on.iter().any(|key| {
        items
            .get(key.as_str())
            .is_none_or(|dep| dep.state != "done")
    })
}

/// Build one deterministic shadow receipt from saved keeper, batch, writer and admission rows.
pub(super) fn replay(input: Value) -> Result<Value, String> {
    let snapshot: Snapshot = serde_json::from_value(input).map_err(|err| err.to_string())?;
    if snapshot.sample_id.trim().is_empty()
        || snapshot.hosts.is_empty()
        || snapshot.hosts.iter().any(|h| h.trim().is_empty())
    {
        return Err("saved priority pass requires a sample ID and valid hosts".into());
    }
    let compile_admission = compile_admission(&snapshot.compile_admission)?;
    let items = index_items(&snapshot.items)?;
    let Writers {
        busy_by_host,
        mut owners,
        held,
    } = saved_writers(&snapshot, &items)?;

    let mut ready = BTreeSet::new();
    for key in &snapshot.ready {
        let item = items
            .get(key.as_str())
            .ok_or_else(|| format!("unknown ready keeper key {key}"))?;
        if item.state == "open"
            && !owners.contains_key(key.as_str())
            && !pending_dependency(item, &items)
        {
            ready.insert(key.as_str());
        }
    }

    let mut batch_order = BTreeMap::new();
    let mut batch_ids = BTreeSet::new();
    for batch in &snapshot.batches {
        if batch.id.trim().is_empty() || batch.item_keys.is_empty() || !batch_ids.insert(&batch.id)
        {
            return Err(format!("invalid or duplicate saved batch {}", batch.id));
        }
        let mut priority = 0;
        for key in &batch.item_keys {
            claim(&items, &mut owners, key, &batch.id, false)?;
            priority = priority.max(items[key.as_str()].effective());
        }
        batch_order.insert((Reverse(priority), &batch.id), batch);
    }

    let unbatched: Vec<_> = ready
        .iter()
        .filter(|key| !owners.contains_key(**key) && items[**key].effective() >= 8)
        .map(|key| items[*key])
        .collect();
    let ready_unbatched_p8_plus = unbatched.len();
    let mut ready_unbatched_by_priority = HighPriorityCounts::default();
    for item in &unbatched {
        ready_unbatched_by_priority.record(item.effective());
    }
    let occupied = busy_by_host.values().map(|host| host.total).sum();
    let slots = if snapshot.quota_available {
        B15_SCENARIO_WRITER_TARGET.saturating_sub(occupied)
    } else {
        0
    };
    let runs: Vec<_> = snapshot.runs.iter().map(|row| row.run.clone()).collect();
    let selection = selection::select(batch_order, unbatched, &items, &ready, held, &runs, slots);
    let busy_writers_by_host: BTreeMap<_, _> = busy_by_host
        .iter()
        .map(|(host, writers)| (host, writers.total))
        .collect();
    let busy_writers_by_host_and_priority: BTreeMap<_, _> = busy_by_host
        .iter()
        .map(|(host, writers)| (host, &writers.by_priority))
        .collect();

    let mut priority_counts = BTreeMap::from([(9, (0, 0)), (10, (0, 0))]);
    let ledger: BTreeMap<_, _> = items
        .iter()
        .map(|(&key, item)| {
            let is_ready = ready.contains(key);
            let left = !matches!(item.state.as_str(), "done" | "cancelled");
            if let Some((ready_count, left_count)) = priority_counts.get_mut(&item.effective()) {
                *ready_count += usize::from(is_ready);
                *left_count += usize::from(left);
            }
            (key, json!({"priority": item.effective(), "ready": is_ready, "left": left, "owner": owners.get(key)}))
        })
        .collect();
    let priority_counts: BTreeMap<_, _> = priority_counts
        .into_iter()
        .map(|(priority, (ready, left))| (priority, json!({"ready": ready, "left": left})))
        .collect();

    Ok(json!({
        "mode": "SHADOW", "sample_id": snapshot.sample_id, "as_of": snapshot.as_of,
        "busy_writers_by_host": busy_writers_by_host, "writer_target": B15_SCENARIO_WRITER_TARGET,
        "busy_writers_by_host_and_priority": busy_writers_by_host_and_priority,
        "ready_unbatched_p8_plus": ready_unbatched_p8_plus, "priority_counts": priority_counts,
        "ready_unbatched_by_priority": ready_unbatched_by_priority,
        "ledger": ledger, "selected_batches": selection.saved, "held_batches": selection.held,
        "new_batches": selection.proposed, "priority_held_unbatched": selection.priority_held,
        "compile_admission": compile_admission
    }))
}
