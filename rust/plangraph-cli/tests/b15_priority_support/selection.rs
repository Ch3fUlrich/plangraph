use super::{
    pending_dependency, scope_conflict, valid_scope, Batch, Item, Items, SavedBatchOrder,
    HIGH_PRIORITY,
};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use plangraph_cli::feeder::{pick, pick_batch, Policy, Run};
use serde_json::json;

#[derive(Default)]
pub(super) struct Selection<'a> {
    pub(super) saved: Vec<&'a str>,
    pub(super) held: BTreeMap<&'a str, &'static str>,
    pub(super) proposed: Vec<Vec<String>>,
    pub(super) priority_held: Vec<&'a str>,
}

impl<'a> Selection<'a> {
    fn reserve_saved(
        &mut self,
        batch: &'a Batch,
        items: &Items<'a>,
        ready: &BTreeSet<&str>,
        held: &mut Vec<&'a str>,
        defer: bool,
    ) {
        let reason = batch_hold(batch, items, ready, held)
            .or_else(|| defer.then_some("higher_priority_ready"));
        if let Some(reason) = reason {
            self.held.insert(batch.id.as_str(), reason);
            return;
        }
        self.saved.push(batch.id.as_str());
        for key in &batch.item_keys {
            held.extend(items[key.as_str()].files.iter().map(String::as_str));
        }
    }
}

pub(super) fn select<'a>(
    saved: SavedBatchOrder<'a>,
    unbatched: Vec<&'a Item>,
    items: &Items<'a>,
    ready: &BTreeSet<&str>,
    mut held: Vec<&'a str>,
    runs: &[Run],
    slots: usize,
) -> Selection<'a> {
    let mut result = Selection::default();
    let (higher, lower): (Vec<_>, Vec<_>) = unbatched
        .into_iter()
        .partition(|item| item.effective() >= HIGH_PRIORITY);
    let mut saved = saved.into_iter().peekable();
    while saved
        .peek()
        .is_some_and(|((Reverse(priority), _), _)| *priority >= HIGH_PRIORITY)
    {
        let (_, batch) = saved.next().expect("peeked higher-priority batch");
        result.reserve_saved(batch, items, ready, &mut held, false);
    }

    // A lower-priority saved batch must not reserve a scope ahead of an eligible new P10/P9.
    let (higher_available, high_proposals) = propose_batches(higher, &mut held, runs, slots);
    let defer_lower = !result.saved.is_empty() || higher_available;
    for (_, batch) in saved {
        result.reserve_saved(batch, items, ready, &mut held, defer_lower);
    }

    if defer_lower {
        let policy = Policy::default();
        result.priority_held = lower
            .iter()
            .filter(|item| valid_scope(&item.files) && !scope_conflict(&item.files, &held))
            .filter(|item| pick(&json!({"items": [item]}), runs, &policy).is_some())
            .map(|item| item.key.as_str())
            .collect();
        result.proposed = high_proposals;
    } else if slots > 0 {
        (_, result.proposed) = propose_batches(lower, &mut held, runs, slots);
    }
    result
}

fn batch_hold(
    batch: &Batch,
    items: &Items<'_>,
    ready: &BTreeSet<&str>,
    held: &[&str],
) -> Option<&'static str> {
    let members = || batch.item_keys.iter().map(|key| items[key.as_str()]);
    if members().any(|item| pending_dependency(item, items)) {
        Some("dependency_pending")
    } else if members().any(|item| !ready.contains(item.key.as_str())) {
        Some("not_ready")
    } else if members().any(|item| !valid_scope(&item.files)) {
        Some("missing_or_invalid_write_set")
    } else if members().any(|item| scope_conflict(&item.files, held)) {
        Some("write_set_overlap")
    } else {
        None
    }
}

fn propose_batches<'a>(
    queue: Vec<&'a Item>,
    held: &mut Vec<&'a str>,
    runs: &[Run],
    slots: usize,
) -> (bool, Vec<Vec<String>>) {
    let mut by_priority: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for item in queue {
        by_priority.entry(item.effective()).or_default().push(item);
    }

    let policy = Policy::default();
    // Each proposed batch becomes a simulated run so later picks see the family and
    // write-set claims the feeder would have after launching it.
    let mut simulated = runs.to_vec();
    let mut proposed = Vec::new();
    // The shared picker orders by PR and CI class first. Reserve higher-priority scopes
    // before offering lower-priority rows to it.
    for mut tier in by_priority.into_values().rev() {
        loop {
            tier.retain(|item| valid_scope(&item.files) && !scope_conflict(&item.files, held));
            let picked = pick_batch(&json!({"items": tier}), &simulated, &policy);
            if picked.is_empty() {
                break;
            }
            // At zero slots, detect eligible higher work without reserving a write set.
            if slots == 0 {
                return (true, proposed);
            }
            let files: Vec<String> = picked.iter().flat_map(|task| task.files.clone()).collect();
            let keys: Vec<_> = picked.into_iter().map(|task| task.key).collect();
            tier.retain(|item| {
                if keys.contains(&item.key) {
                    held.extend(item.files.iter().map(String::as_str));
                    false
                } else {
                    true
                }
            });
            simulated.push(Run {
                item_key: keys[0].clone(),
                item_keys: keys.clone(),
                files,
                status: "running".into(),
                role: "implement".into(),
                ..Run::default()
            });
            proposed.push(keys);
            if proposed.len() == slots {
                return (true, proposed);
            }
        }
    }
    (!proposed.is_empty(), proposed)
}
