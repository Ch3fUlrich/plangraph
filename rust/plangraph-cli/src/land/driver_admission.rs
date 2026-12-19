//! Turn available CI slots and reserved train parts into new candidates.
use super::{cli, combine, rebuild, Answer, Manifest, PartIn, Request};
use crate::land::admission;
use serde_json::{json, Value};
use std::path::Path;

/// Start disjoint stacks in free slots while honoring the reservations of parked trains.
pub(super) fn admit<'a>(
    repo: &Path,
    request: &Request,
    main: &Answer,
    occupied_slots: usize,
    covered: impl Iterator<Item = &'a Manifest>,
    pace: Option<&crate::land::train_pace::Pace>,
) -> Result<Value, String> {
    let wait = || json!({"action":"wait","base":main.tip});
    let Some(capacity) = &request.admission else {
        return Ok(wait());
    };
    let manifests: Vec<_> = covered.cloned().collect();
    let reserved = combine::source_parts(&manifests)?;
    let free = 2usize.saturating_sub(occupied_slots);
    let mut ready: Vec<PartIn> = cli::read(&capacity.ready.to_string_lossy())?;
    ready.retain(|part| !pace.is_some_and(|pace| pace.part_is_parked(&part.head)));
    let (_, ready) = request.batches.admitted(ready, false, |part| part);
    let candidates = admission::select(
        repo,
        &main.tip,
        &ready,
        &reserved,
        capacity.free_hosts.min(free),
        capacity.free_runners.min(free),
        pace.map_or(crate::land::split::START_SIZE, |pace| pace.cap()),
    )?;
    if candidates.is_empty() {
        return Ok(wait());
    }
    let candidates = candidates
        .into_iter()
        .map(|parts| rebuild(repo, request, main, parts, &[]))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!({"action":"test_parallel","base":main.tip,"candidates":candidates}))
}
