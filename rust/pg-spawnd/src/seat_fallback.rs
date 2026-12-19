//! The two fallback review seats (rule 3.66 f10): when the queued smart leg times out or is limited,
//! the seat is replaced by one seat on each required OpenCode leg, and the answer is one seat group.
use crate::errors::{RefusalKind, ToolError};
use crate::placement::Args;
use pg_worker_core::review_split::REQUIRED_LEGS;
use pg_worker_core::run::supervisor::Supervisor;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, Mutex, Weak},
};

/// Set on the request of a fallback seat. Only the spawner sets it, once: a fallback seat that cannot
/// start its own groups fails its group and never starts the fallback pair again.
pub(crate) const FLAG: &str = "seat_fallback";

/// Muse and SubQ, the two required seats (D-7192); both must start or none does.
pub(crate) const LEGS: [&str; 2] = [REQUIRED_LEGS[0].0[0], REQUIRED_LEGS[1].0[0]];

pub(crate) fn smart_alternates(plan: &Value) -> Option<&[Value]> {
    plan["smart_review_candidates"]
        .as_array()
        .filter(|ids| !ids.is_empty())
        .map(Vec::as_slice)
}

pub(crate) struct Followup {
    supervisor: Weak<Supervisor>,
    jobs: Arc<Mutex<BTreeMap<String, String>>>,
    host: String,
}

impl Followup {
    pub(crate) fn new(runs: &crate::runs::Runs, host: &str) -> Self {
        Self {
            supervisor: Arc::downgrade(&runs.supervisor),
            jobs: runs.jobs.clone(),
            host: host.into(),
        }
    }

    pub(crate) fn start(
        self,
        state: &Path,
        args: &Args,
        source: &Value,
    ) -> Result<Value, ToolError> {
        let supervisor = self
            .supervisor
            .upgrade()
            .ok_or_else(|| refused("seat supervisor stopped".into()))?;
        let runs = crate::runs::Runs {
            supervisor,
            jobs: self.jobs,
        };
        let mut args = args.clone();
        args.insert("wait_seconds".into(), json!(0));
        if let Some(reference) = args
            .get_mut("card")
            .and_then(|card| card.get_mut("diff_ref"))
            .and_then(Value::as_object_mut)
        {
            for (regular, registered, field) in [
                ("base", "base_sha", "review_base"),
                ("head", "head_sha", "head_sha"),
            ] {
                let sha = source[field]
                    .as_str()
                    .filter(|sha| sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()))
                    .ok_or_else(|| {
                        refused(
                            "seat_fallback_unverified_diff: smart run did not pin the diff".into(),
                        )
                    })?;
                let key = if reference.contains_key(registered) {
                    registered
                } else {
                    regular
                };
                reference.insert(key.into(), json!(sha));
            }
        }
        let group = crate::spawn::cover_with_fallback(
            state,
            &args,
            &self.host,
            &runs,
            &json!("review"),
            &[],
            0,
            None,
        )?;
        Ok(json!({
            "seat_group": group["seat_group"], "status": group["status"],
            "reason": group["reason"], "groups": group["groups"],
            "incomplete": group["incomplete"], "unstarted_groups": group["unstarted_groups"],
        }))
    }
}

fn refused(message: String) -> ToolError {
    ToolError::Refused {
        kind: RefusalKind::Spawn,
        message,
        legs: vec![],
    }
}

/// One seat plan per fallback leg, taken from the route of the same request without the leg selector.
pub(crate) fn seat_plans(open_route: &Value) -> Result<Vec<Value>, ToolError> {
    let legs = open_route["legs"].as_array().map_or(&[][..], Vec::as_slice);
    REQUIRED_LEGS
        .iter()
        .map(|(choices, _)| {
            let leg = choices
                .iter()
                .find_map(|id| legs.iter().find(|leg| leg["id"] == *id))
                .ok_or_else(|| {
                    let primary = choices[0];
                    let message = format!(
                        "seat_fallback_unavailable: {primary} is not in the review route; no fallback seat started"
                    );
                    refused(message)
                })?;
            let mut plan = open_route.clone();
            plan["first_leg"] = leg.clone();
            plan["legs"] = json!([leg]);
            Ok(plan)
        })
        .collect()
}

/// The run ids a seat launch answered with: one record, or a seat group when the seat split.
fn run_ids(answer: &Value) -> Result<Vec<String>, ToolError> {
    let ids: Vec<String> = match (answer["run_id"].as_str(), answer["seats"].as_array()) {
        (Some(id), _) => vec![id.to_owned()],
        (None, Some(seats)) => seats
            .iter()
            .filter_map(|seat| seat["run_id"].as_str().map(str::to_owned))
            .collect(),
        _ => vec![],
    };
    if ids.is_empty() {
        return Err(ToolError::Internal("fallback seat has no run id".into()));
    }
    Ok(ids)
}

/// A seat group answer that did not start every group leaves paths unreviewed: that is a failure of
/// the seat, whatever the runs it did start say.
fn uncovered(answer: &Value) -> Result<(), ToolError> {
    // `incomplete` is set by every failed seat group; the count alone can read zero when the run ids
    // outnumber the planned groups.
    let left = answer["unstarted_groups"].as_u64().unwrap_or(0);
    if left > 0 || answer["incomplete"] == json!(true) {
        return Err(refused(format!(
            "seat_fallback_incomplete: a fallback seat did not cover its paths ({left} group(s) unstarted): {}",
            answer["reason"].as_str().unwrap_or("no reason")
        )));
    }
    Ok(())
}

/// What a fallback start left running: every started run id, and the failure that stopped the rest.
pub(crate) struct Started {
    pub ids: Vec<String>,
    pub failure: Option<ToolError>,
}

/// Starts both fallback seats through `start` (which launches one seat without waiting and answers
/// with its record). A launch that fails after another seat started stops there and keeps the started
/// run ids in `Started`; `Err` only when no seat could be planned, so nothing started.
pub(crate) fn start_seats(
    open_route: &Value,
    start: impl FnMut(Value) -> Result<Value, ToolError>,
) -> Result<Started, ToolError> {
    Ok(start_plans(seat_plans(open_route)?, start))
}

/// Keep partial dispatch evidence when a planned slot fails to launch.
fn start_plans(
    plans: Vec<Value>,
    mut start: impl FnMut(Value) -> Result<Value, ToolError>,
) -> Started {
    let mut started = Started {
        ids: vec![],
        failure: None,
    };
    for plan in plans {
        let answer = match start(plan) {
            Ok(answer) => answer,
            Err(error) => {
                started.failure = Some(error);
                break;
            }
        };
        // A seat that split keeps every run it started, and its own failure to start the rest.
        match run_ids(&answer) {
            Ok(ids) => started.ids.extend(ids),
            Err(error) => {
                started.failure = Some(error);
                break;
            }
        }
        if let Err(error) = uncovered(&answer) {
            started.failure = Some(error);
            break;
        }
    }
    started
}

/// The request for a fallback seat: no leg selector, no reservation claim, and (for a split review)
/// only the paths that no started group covers.
pub(crate) fn seat_args(args: &Args, paths: Option<&[String]>) -> Args {
    let mut open = args.clone();
    open.remove("leg");
    open.remove(crate::seat_admission::TOKEN_FIELD);
    open.insert(FLAG.into(), json!(true));
    if let Some(paths) = paths {
        if let Some(diff_ref) = open
            .get_mut("card")
            .and_then(|card| card.get_mut("diff_ref"))
            .and_then(Value::as_object_mut)
        {
            diff_ref.insert("paths".into(), json!(paths));
        }
    }
    open
}

/// Both fallback seats review `paths` (the whole request when `None`) next to the runs already
/// `started`; every run id stays in one seat group, and any failure to start or to cover the paths
/// fails that group instead of dropping it. `route` answers the open route of the request and `start`
/// launches one seat without waiting.
pub(crate) fn cover(
    state: &std::path::Path,
    args: &Args,
    started: &[String],
    total: usize,
    paths: Option<&[String]>,
    route: impl FnOnce(&Args) -> Result<Value, ToolError>,
    mut start: impl FnMut(&Args, Value) -> Result<Value, ToolError>,
) -> Result<Value, ToolError> {
    let group = format!(
        "seats-{}",
        &pg_worker_core::run::record::new_run_id()["run-".len()..]
    );
    let open = seat_args(args, paths);
    let mut seat = open.clone();
    seat.insert("wait_seconds".into(), json!(0));
    let mut ids = started.to_vec();
    let begun = route(&open).and_then(|route| start_seats(&route, |plan| start(&seat, plan)));
    let failure = match begun {
        Ok(begun) => {
            ids.extend(begun.ids);
            begun.failure
        }
        Err(error) => Some(error),
    };
    if let Some(error) = failure {
        return crate::review_split::unstarted_groups(state, &group, &ids, total, error);
    }
    crate::review_split::finish_group_seats(state, &group, &ids, args.get("wait_seconds"), false)
}

#[path = "selected_review.rs"]
mod selected;
pub(crate) use selected::bind_coverage;
pub(crate) use selected::dispatch as selected_pair;

/// Private request metadata set only after the paired dispatch owns its seat group.
pub(crate) const SELECTED_GROUP: &str = "selected_review_group";

#[cfg(test)]
#[path = "seat_fallback_tests.rs"]
mod tests;
