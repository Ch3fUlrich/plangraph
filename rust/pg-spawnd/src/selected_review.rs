//! Dispatch a paired review with the existing allocator's exclusive family assignments.

use super::{refused, run_ids, uncovered, FLAG, SELECTED_GROUP};
use crate::{errors::ToolError, placement::Args};
use pg_worker_core::run::record::{new_run_id, Status};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::BTreeMap, path::Path, process::Command, time::Duration};

#[derive(Deserialize)]
struct Allocation {
    spares: Vec<Vec<Value>>,
    owners: BTreeMap<String, usize>,
    families: BTreeMap<String, String>,
}

/// Ask the compatibility allocator for the canonical family ownership of this route.
fn allocate(mut python: Command, route: &Value, writers: &Value) -> Result<Allocation, ToolError> {
    let payload = json!({"route":route,"writers":writers}).to_string();
    python.args([
        "-c",
        r#"
import json, sys
from types import SimpleNamespace
from plangraph.planner.seats import seat_family
from plangraph.spawner.seat_artifact import reserve_seat_families

request = json.load(sys.stdin)
route = request['route']
plan = SimpleNamespace(legs=list(map(lambda leg: SimpleNamespace(**leg), route['legs'])),
                       review_seats=list(map(lambda leg: SimpleNamespace(**leg), route['review_seats'])),
                       reasons=route.get('reasons', ()))
spares, owners = reserve_seat_families(plan, request['writers'])
print(json.dumps(dict(spares=[[vars(leg) for leg in slot] for slot in spares],
                      owners=owners, families={leg.id: seat_family(leg.family)
                                               for leg in [*plan.legs, *plan.review_seats]})))
"#,
    ]);
    let (code, bytes, reason) =
        crate::adapter::run_command_input(python, Duration::from_secs(30), Some(&payload))?;
    if code != 0 {
        return Err(refused(format!("review seat allocation: {reason}")));
    }
    serde_json::from_slice(&bytes)
        .map_err(|_| ToolError::Internal("invalid review seat allocation".into()))
}

/// Dispatch the two slots assigned by the canonical family allocator.
pub(crate) fn dispatch(
    state: &Path,
    host: &str,
    args: &Args,
    route: &Value,
    start: impl FnMut(&Args, Value) -> Result<Value, ToolError>,
) -> Result<Value, ToolError> {
    dispatch_using(
        state,
        host,
        args,
        route,
        pg_worker_core::writer_families::python_command(None),
        start,
    )
}

/// Launch independent slots using only their owned legs, and collect their exact receipts.
fn dispatch_using(
    state: &Path,
    host: &str,
    args: &Args,
    route: &Value,
    python: Command,
    mut start: impl FnMut(&Args, Value) -> Result<Value, ToolError>,
) -> Result<Value, ToolError> {
    let Some([first, second]) = route["review_seats"].as_array().map(Vec::as_slice) else {
        return Err(refused("verdict=MISSING second family".into()));
    };
    let writers = crate::launch::review_writers(state, args)?;
    let allocation = allocate(python, route, &writers)?;
    if allocation.spares.len() != 2 {
        return Err(ToolError::Internal(
            "invalid paired review allocation".into(),
        ));
    }
    let group = format!("seats-{}", &new_run_id()["run-".len()..]);
    let dry = args.get("dry_run") == Some(&json!(true));
    let no_fallthrough = args.get("no_fallthrough") == Some(&json!(true));
    let mut seat = args.clone();
    seat.insert("wait_seconds".into(), json!(0));
    // The slot can retry its assigned legs without triggering a new global weak pair.
    seat.insert(FLAG.into(), json!(true));
    seat.insert(SELECTED_GROUP.into(), json!(group));

    let mut receipts = Vec::new();
    for (slot, (primary, spares)) in [first, second]
        .into_iter()
        .zip(allocation.spares)
        .enumerate()
    {
        let mut plan = route.clone();
        plan["review_seats"] = json!([primary]);
        let mut coverage = route["seat_coverage"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|row| row["leg"] == primary["id"])
            .cloned()
            .unwrap_or_else(|| json!({"leg":primary["id"]}));
        let families: Vec<_> = allocation
            .owners
            .iter()
            .filter_map(|(family, &owner)| (owner == slot).then_some(family))
            .collect();
        let mut legs = vec![primary.clone()];
        if !no_fallthrough {
            legs.extend(spares);
        }
        let leg_families = legs
            .iter()
            .filter_map(|leg| {
                let id = leg["id"].as_str()?;
                Some((id, allocation.families.get(id)?))
            })
            .collect::<BTreeMap<_, _>>();
        coverage["seat_group"] = json!(group);
        coverage["eligible_families"] = json!(families);
        coverage["eligible_leg_families"] = json!(leg_families);
        plan["seat_coverage"] = json!([coverage]);
        let result = launch_slot(state, host, &seat, plan, &legs, &mut start)?;
        receipts.push(result);
    }
    if dry {
        return Ok(json!({"seats": receipts}));
    }
    let ids = receipts
        .iter()
        .map(run_ids)
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    if let Some(error) = receipts.iter().find_map(|receipt| uncovered(receipt).err()) {
        return crate::review_split::unstarted_groups(state, &group, &ids, 2, error);
    }
    crate::review_split::finish_group_seats(state, &group, &ids, args.get("wait_seconds"), false)
}

/// Bind the current attempt to its slot without changing the slot's original family ownership.
pub(crate) fn bind_coverage(
    plan: &mut Value,
    group: &Value,
    leg: &Value,
) -> Result<bool, ToolError> {
    let Some(slot) = plan["seat_coverage"].as_array_mut().and_then(|rows| {
        rows.iter_mut().find(|row| {
            group.is_string()
                && row["seat_group"] == *group
                && row["eligible_leg_families"].is_object()
        })
    }) else {
        return Ok(false);
    };
    let family = leg["id"]
        .as_str()
        .and_then(|id| slot["eligible_leg_families"].get(id))
        .filter(|family| {
            slot["eligible_families"]
                .as_array()
                .is_some_and(|families| families.contains(family))
        })
        .cloned()
        .ok_or_else(|| refused("review leg is outside its assigned family reservation".into()))?;
    slot["leg"] = leg["id"].clone();
    slot["family"] = leg["family"].clone();
    slot["keeper_family"] = family;
    Ok(true)
}

/// Advance an unlaunched slot on a named capacity or host refusal and retain its audit.
fn launch_slot(
    state: &Path,
    host: &str,
    args: &Args,
    mut plan: Value,
    legs: &[Value],
    start: &mut impl FnMut(&Args, Value) -> Result<Value, ToolError>,
) -> Result<Value, ToolError> {
    for (index, leg) in legs.iter().enumerate() {
        plan["first_leg"] = leg.clone();
        plan["legs"] = json!(legs[index..]);
        bind_coverage(&mut plan, &args[SELECTED_GROUP], leg)?;
        let error = match start(args, plan.clone()) {
            Ok(receipt) => return Ok(receipt),
            Err(error) => error,
        };
        let can_advance = crate::seat_admission::is_queue_refusal(&error)
            || crate::spawn::review_host_refusal(&error).is_some();
        let detail = error.into_error_data();
        crate::spawn::push_route_skip(&mut plan, &detail.message, Value::Null);
        if !can_advance || index + 1 == legs.len() {
            plan["first_leg"] = legs[0].clone();
            plan["legs"] = json!(legs);
            bind_coverage(&mut plan, &args[SELECTED_GROUP], &legs[0])?;
            let diff = &args["card"]["diff_ref"];
            return crate::spawn::save(
                state,
                host,
                json!({
                    "role":"review", "chosen_leg":legs[0], "plan":plan,
                    "seat_group":args[SELECTED_GROUP], "exit_code":detail.data.as_ref().map_or(json!(2), |data| data["exit_code"].clone()),
                    "refusal":detail.data.as_ref().map_or(Value::Null, |data| data["type"].clone()),
                    "reason":"review_seat_prelaunch", "error":detail.message,
                    "card_hash":crate::pyjson::card_hash(&args["card"]),
                    "head_sha":diff.get("head_sha").or_else(|| diff.get("head")),
                }),
                Status::Refused,
            );
        }
    }
    Err(ToolError::Internal(
        "selected review slot has no leg".into(),
    ))
}

#[cfg(test)]
#[path = "selected_review_tests.rs"]
mod tests;
