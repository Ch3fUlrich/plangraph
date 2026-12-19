//! Muse leg ordering and required review seats.
use super::{is_muse, leg, LEG};
use crate::{
    errors::ToolError,
    placement::{parameter, Args},
};
use pg_worker_core::review_split::REQUIRED_LEGS;
use serde_json::{json, Value};
use std::path::Path;

/// Whether the request explicitly selects the registered Muse CLI leg.
pub(crate) fn pinned(args: &Args) -> bool {
    args.get("leg") == Some(&LEG["id"])
        || (args.get("leg").is_none_or(Value::is_null) && args.get("model") == Some(&LEG["model"]))
}

/// Add the host-local leg while keeping the legacy route's other seats and order.
pub(crate) fn extend_route(plan: &mut Value, args: &Args, installed: bool) {
    let role = args
        .get("role")
        .and_then(Value::as_str)
        .unwrap_or("implement");
    let selected = pinned(args);
    if !LEG["roles"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry == role)
        || (!selected
            && ["leg", "model"]
                .iter()
                .any(|key| args.get(*key).is_some_and(|value| !value.is_null())))
    {
        return;
    }
    let card = &args["card"];
    let excluded = args
        .get("writer_families")
        .into_iter()
        .filter_map(Value::as_array)
        .flatten()
        .chain(args.get("review_of"))
        .chain(
            plan["seat_coverage"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|seat| seat["covers"].as_array())
                .flatten(),
        )
        .filter_map(Value::as_str)
        .any(|family| family.eq_ignore_ascii_case("muse") || family.eq_ignore_ascii_case("meta"));
    let reason = if !installed {
        "client_missing"
    } else if role == "review" && excluded {
        "excluded_family"
    } else if role == "review" && (card["review_parts"] == true || card["witness_required"] == true)
    {
        "gateway_witness_required"
    } else if card["privacy"] == "sensitive"
        || card["privacy_sensitive"] == true
        || card["risk_tags"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|tag| tag == "auth" || tag == "secrets")
    {
        "sensitive_material"
    } else if args.get("require_bench") == Some(&json!(true)) {
        "benchmark_unmeasured"
    } else if card["estimate_tokens"].as_u64() > LEG["max_request_tokens"].as_u64() {
        "max_request_tokens"
    } else {
        ""
    };
    if !reason.is_empty() {
        if plan["skipped"].is_null() {
            plan["skipped"] = json!([]);
        }
        if let Some(skips) = plan["skipped"].as_array_mut() {
            skips.push(json!({"leg":LEG["id"],"reason":reason}));
        }
        return;
    }
    let before = |id: &Value| LEG["before"].as_array().unwrap().contains(id);
    let Some(legs) = plan["legs"].as_array_mut() else {
        return;
    };
    let index = legs
        .iter()
        .position(|leg| before(&leg["id"]))
        .unwrap_or_else(|| {
            if role == "review" {
                legs.iter()
                    .position(|leg| leg["family"] == "subq")
                    .unwrap_or(legs.len())
            } else {
                legs.len()
            }
        });
    if selected {
        legs.insert(0, leg().clone());
        if args.get("no_fallthrough") == Some(&json!(true)) {
            legs.truncate(1);
        }
    } else {
        legs.insert(index, leg().clone());
    }
    plan["first_leg"] = plan["legs"][0].clone();
    if role != "review" || selected {
        plan["error"] = Value::Null;
    }
    if role == "review" {
        replace_seat(plan, before);
        if card["required_review_pair"] == true {
            require_pair(plan, args);
        }
    }
}

/// Preserve the required Muse and SubQ coverage, with routed quota substitutes.
fn require_pair(plan: &mut Value, args: &Args) {
    let legs = plan["legs"].as_array().unwrap();
    let muse = legs.iter().find(|candidate| is_muse(candidate)).unwrap();
    let [subq, substitutes @ ..] = REQUIRED_LEGS[1].0 else {
        unreachable!("the required SubQ slot has a primary leg");
    };
    let routed_leg = |id| legs.iter().find(|leg| leg["id"] == id);
    let second = routed_leg(*subq).or_else(|| substitutes.iter().find_map(|&id| routed_leg(id)));
    let seats: Vec<_> = std::iter::once(muse).chain(second).cloned().collect();
    let coverage: Vec<_> = seats
        .iter()
        .map(|seat| json!({"leg":seat["id"],"covers":args.get("writer_families")}))
        .collect();
    plan["first_leg"] = seats[0].clone();
    plan["legs"]
        .as_array_mut()
        .unwrap()
        .sort_by_key(|candidate| !is_muse(candidate));
    plan["review_seats"] = json!(seats);
    plan["seat_coverage"] = json!(coverage);
    plan["smart_review_candidates"] = Value::Null;
    if seats.len() < 2 {
        plan["error"] = json!("verdict=MISSING second family");
    } else {
        plan["error"] = Value::Null;
    }
}

/// Keep the coverage and smart-seat admission metadata attached to the selected seat.
fn replace_seat(plan: &mut Value, before: impl Fn(&Value) -> bool) {
    if let Some(seats) = plan["review_seats"].as_array_mut() {
        if let Some(seat) = seats.iter_mut().find(|seat| before(&seat["id"])) {
            *seat = leg().clone();
        } else if seats.is_empty() {
            seats.push(leg().clone());
        }
    }
    for coverage in plan["seat_coverage"].as_array_mut().into_iter().flatten() {
        if before(&coverage["leg"]) {
            coverage["leg"] = LEG["id"].clone();
        }
    }
    if let Some(smart) = plan["smart_review_candidates"].as_array_mut() {
        if let Some(index) = smart.iter().position(before) {
            smart.insert(index, LEG["id"].clone());
        }
    }
    if let Some(bounds) = plan["seat_admission"]["legs"].as_object_mut() {
        if let Some(limit) = bounds.get(REQUIRED_LEGS[0].0[0]).cloned() {
            bounds.insert(LEG["id"].as_str().unwrap().into(), limit);
        }
    }
}

/// Launch the routed pair on the local supervisor, bounding each slot to its own family.
pub(crate) fn dispatch_seats(
    state: &Path,
    args: &Args,
    host: &str,
    runs: &crate::runs::Runs,
    route: &Value,
) -> Result<Value, ToolError> {
    dispatch_seats_with(state, args, route, |args, plan| {
        runs.spawn(state, args, host, json!("review"), plan)
    })
}

/// Admit each slot and dispatch it through the supplied run launcher.
pub(super) fn dispatch_seats_with(
    state: &Path,
    args: &Args,
    route: &Value,
    spawn: impl Fn(&Args, Value) -> Result<Value, ToolError> + Sync,
) -> Result<Value, ToolError> {
    let seats = route
        .get("muse_pair_slots")
        .unwrap_or(&route["review_seats"])
        .as_array()
        .ok_or_else(|| parameter("review route has no seats"))?;
    if seats.len() < 2 || !route["error"].is_null() {
        return Err(parameter(
            "verdict=MISSING second family on the review route",
        ));
    }
    let routed = route["legs"]
        .as_array()
        .ok_or_else(|| parameter("review route has no legs"))?;
    let dry = args.get("dry_run") == Some(&json!(true));
    let admitted = seats
        .iter()
        .map(|seat| admit_slot(state, args, route, seat, routed, dry))
        .collect::<Result<Vec<_>, _>>()?;
    let receipts = std::thread::scope(|scope| {
        let pending: Vec<_> = admitted
            .into_iter()
            .map(|(route, reservation)| {
                let mut seat_args = args.clone();
                if let Some(slot) = &reservation {
                    seat_args.insert(
                        crate::seat_admission::TOKEN_FIELD.into(),
                        json!(slot.token()),
                    );
                }
                let spawn = &spawn;
                scope.spawn(move || {
                    let _reservation = reservation;
                    spawn(&seat_args, route)
                })
            })
            .collect();
        pending
            .into_iter()
            .map(|seat| {
                seat.join()
                    .unwrap_or_else(|_| Err(parameter("review seat dispatch failed")))
            })
            .collect::<Vec<_>>()
    });
    save_dispatched_group(state, receipts, dry)
}

/// Try the primary slot and the routed substitutes before running either seat.
fn admit_slot(
    state: &Path,
    args: &Args,
    route: &Value,
    seat: &Value,
    routed: &[Value],
    dry: bool,
) -> Result<(Value, Option<crate::seat_admission::Reservation>), ToolError> {
    let mut candidates: Vec<_> = routed
        .iter()
        .filter(|leg| leg["id"] == seat["id"])
        .take(1)
        .collect();
    if args.get("no_fallthrough") != Some(&json!(true)) {
        let substitutes = if is_muse(seat) {
            REQUIRED_LEGS[0].0
        } else {
            seat["id"]
                .as_str()
                .and_then(|id| REQUIRED_LEGS.iter().find(|(ids, _)| ids.contains(&id)))
                .map_or(&[][..], |(ids, _)| *ids)
        };
        for &id in substitutes {
            if seat["id"] != id {
                candidates.extend(routed.iter().find(|candidate| candidate["id"] == id));
            }
        }
    }
    let mut refusal = None;
    for (index, candidate) in candidates.iter().enumerate() {
        let reservation = if dry {
            Ok(None)
        } else {
            crate::seat_admission::reserve_now(state, candidate, &route["seat_admission"])
        };
        match reservation {
            Ok(reservation) => {
                let mut plan = route.clone();
                plan["first_leg"] = (*candidate).clone();
                plan["legs"] = json!(candidates[index..]);
                plan["smart_review_candidates"] = Value::Null;
                return Ok((plan, reservation));
            }
            Err(error) if crate::seat_admission::is_queue_refusal(&error) => {
                refusal.get_or_insert(error);
            }
            Err(error) => return Err(error),
        }
    }
    Err(refusal.unwrap_or_else(|| parameter("review slot has no leg")))
}

/// Persist started runs even when a seat split into parts or its peer failed admission.
fn save_dispatched_group(
    state: &Path,
    receipts: Vec<Result<Value, ToolError>>,
    dry: bool,
) -> Result<Value, ToolError> {
    let id = pg_worker_core::run::record::new_run_id();
    let group = format!("seats-{}", &id["run-".len()..]);
    let mut records = Vec::new();
    let mut groups = Vec::new();
    let mut failure = None;
    let mut joined_review_required = false;
    for receipt in receipts {
        match receipt {
            Ok(record) if record["run_id"].is_string() => records.push(record),
            Ok(receipt) if receipt["seat_group"].is_string() && receipt["seats"].is_array() => {
                let seats = receipt["seats"].as_array().unwrap();
                if seats.is_empty()
                    || seats.iter().any(|seat| !seat["run_id"].is_string())
                    || receipt["incomplete"] == true
                {
                    failure.get_or_insert_with(|| parameter("review seat group is incomplete"));
                }
                joined_review_required |= receipt["manifest"].is_object();
                records.extend(
                    seats
                        .iter()
                        .filter(|seat| seat["run_id"].is_string())
                        .cloned(),
                );
                groups.push(
                    json!({"seat_group":receipt["seat_group"],"status":receipt["status"],
                    "manifest_digest":receipt["manifest_digest"]}),
                );
            }
            Ok(_) => {
                failure.get_or_insert_with(|| parameter("review seat returned no run receipt"));
            }
            Err(error) => {
                failure.get_or_insert(error);
            }
        }
    }
    if records.is_empty() {
        return Err(failure.unwrap_or_else(|| parameter("review pair returned no run receipts")));
    }
    let status = if failure.is_some() {
        "failed"
    } else if dry {
        "dry_run"
    } else if records.iter().all(|record| record["status"] == "completed") {
        "completed"
    } else if records.iter().any(|record| !crate::runs::terminal(record)) {
        "running"
    } else {
        "failed"
    };
    let mut envelope = json!({"seat_group":group,"seats":records,"status":status});
    if !groups.is_empty() {
        envelope["groups"] = json!(groups);
        envelope["joined_review_required"] = json!(joined_review_required);
    }
    if let Some(error) = failure {
        envelope["incomplete"] = json!(true);
        envelope["reason"] = json!(error.into_error_data().message);
    }
    crate::review_split::save_seat_group(state, &envelope)?;
    Ok(envelope)
}
