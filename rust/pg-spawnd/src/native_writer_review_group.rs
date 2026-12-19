//! Receipt handling for the seat group returned by an unpinned native review.
use super::review::review_record_verdict;
use pg_worker_core::{run::record::valid_run_id, writer_families::keeper_family_table};
use serde_json::{json, Value};
use std::{collections::BTreeSet, path::Path, process::Command};

pub(crate) fn seats(group: &Value) -> Result<&[Value], String> {
    group["seats"]
        .as_array()
        .filter(|seats| !seats.is_empty())
        .map(Vec::as_slice)
        .ok_or_else(|| "review seat group has no records".into())
}

pub(crate) fn live(group: &Value) -> bool {
    group["pending_replacement"] == true
        || seats(group).is_ok_and(|seats| seats.iter().any(crate::late_review::live))
}

fn group_id(group: &Value) -> Result<&str, String> {
    group["seat_group"]
        .as_str()
        .filter(|id| {
            id.strip_prefix("seats-").is_some_and(|suffix| {
                suffix.len() == 32 && suffix.bytes().all(|b| b.is_ascii_hexdigit())
            })
        })
        .ok_or_else(|| "invalid review seat group id".into())
}

pub(crate) fn run_ids(group: &Value) -> Result<Vec<String>, String> {
    group_id(group)?;
    let ids = seats(group)?
        .iter()
        .map(|record| {
            record["run_id"]
                .as_str()
                .filter(|id| valid_run_id(id))
                .map(str::to_owned)
                .ok_or_else(|| "invalid review seat run id".to_owned())
        })
        .collect::<Result<Vec<_>, _>>()?;
    if ids.iter().collect::<BTreeSet<_>>().len() != ids.len() {
        return Err("duplicate review seat run id".into());
    }
    Ok(ids)
}

/// Read the group's durable run set. The only allowed change to a previously returned set is
/// replacement of its single smart seat by two independent seats in the same group.
/// Bound the remote refresh by the caller's remaining review budget.
pub(crate) fn reload(
    state: &Path,
    group: &Value,
    head: &str,
    python: &dyn Fn() -> Command,
    deadline: f64,
) -> Result<Value, String> {
    let id = group_id(group)?;
    let path = state.join("seat-groups").join(format!("{id}.json"));
    let read = || {
        crate::records::read_record_file(&path)
            .map_err(|error| error.into_error_data().message.into_owned())
    };
    let mut receipt = read()?;
    if receipt["seat_group"] == id
        && receipt["overflow_remote"] == true
        && receipt["expected_head"] == head
    {
        let code = "import sys; from pathlib import Path; from plangraph.spawner.seat_artifact import refresh_saved_review_group; refresh_saved_review_group(Path(sys.argv[1]), sys.argv[2], sys.argv[3])";
        // An unavailable worker leaves the origin's last receipt, which can still be pending.
        let mut command = python();
        command.args(["-c", code]).arg(state).args([id, head]);
        if let Err(error) = super::review_route::capture(&mut command, deadline) {
            if error.starts_with("review_deadline:") {
                return Err(error);
            }
        }
        receipt = read()?;
    }
    if receipt["seat_group"] != id {
        return Err("review seat group id changed".into());
    }
    let old_ids = run_ids(group)?;
    let new_ids: Vec<String> = serde_json::from_value(receipt["runs"].clone())
        .map_err(|_| "review seat group run ids unreadable")?;
    let replacement = group["pending_replacement"] == true
        && old_ids.len() == 1
        && receipt["replaced_run"] == old_ids[0]
        && new_ids.len() == 2
        && !new_ids.contains(&old_ids[0]);
    if new_ids != old_ids && !replacement {
        return Err("review seat group run ids changed".into());
    }
    let mut group = group.clone();
    group["seats"] = json!(read_records(state, &new_ids)?);
    group["pending_replacement"] = receipt["pending_replacement"].clone();
    for key in ["incomplete", "unstarted_groups", "joined_review_required"] {
        if let Some(value) = receipt.get(key) {
            group[key] = value.clone();
        }
    }
    if replacement {
        group["replaced_run"] = receipt["replaced_run"].clone();
    }
    run_ids(&group)?;
    Ok(group)
}

fn read_records(state: &Path, ids: &[String]) -> Result<Vec<Value>, String> {
    ids.iter()
        .map(|id| {
            let record = crate::records::read_record(state, &json!(id))
                .map_err(|error| error.into_error_data().message.into_owned())?;
            if record["run_id"] != *id {
                return Err("review seat run id changed".into());
            }
            Ok(record)
        })
        .collect()
}

pub(crate) fn attached(state: &Path, record: &Value) -> Result<Option<Value>, String> {
    let fallback = &record["seat_fallback"];
    if fallback.is_null() {
        return Ok(None);
    }
    if fallback["incomplete"] == true
        || fallback["status"] == "failed" && fallback["seat_group"].is_null()
    {
        return Err(format!(
            "review fallback did not start both seats: {fallback}"
        ));
    }
    group_id(fallback)?;
    let ids = if let Some(ids) = fallback["runs"].as_array() {
        serde_json::from_value::<Vec<String>>(json!(ids))
            .map_err(|_| "review fallback did not report valid run ids")?
    } else {
        fallback["groups"]
            .as_array()
            .ok_or("review fallback did not report its seats")?
            .iter()
            .map(|slot| {
                slot["run_id"]
                    .as_str()
                    .map(str::to_owned)
                    .ok_or("review fallback did not report a run id")
            })
            .collect::<Result<Vec<_>, _>>()?
    };
    let mut group = fallback.clone();
    group["seats"] = json!(read_records(state, &ids)?);
    group["replaced_run"] = record["run_id"].clone();
    Ok(Some(group))
}

/// Combine exact-head seat verdicts after checking the route and excluding writer families.
#[cfg(test)]
pub(crate) fn verdict(
    state: &Path,
    group: &Value,
    head: &str,
    paths: &[String],
    writers: &[String],
    python_src: Option<&Path>,
) -> Result<Value, String> {
    verdict_with_python(state, group, head, paths, writers, &|| {
        pg_worker_core::writer_families::python_command(python_src)
    })
}

/// Verify the seat group using the owning writer's admitted interpreter.
pub(crate) fn verdict_with_python(
    state: &Path,
    group: &Value,
    head: &str,
    paths: &[String],
    writers: &[String],
    python: &dyn Fn() -> Command,
) -> Result<Value, String> {
    if group["verdict"] == "NOREVIEW" {
        return Ok(
            json!({"head":head,"verdict":"no_verdict","status":"no_verdict",
            "reason":"NOREVIEW","text":"VERDICT: NOREVIEW\n"}),
        );
    }
    if group["manifest"].is_object() {
        return super::review_part_join::verdict(state, group, head, writers);
    }
    let ids = run_ids(group)?;
    let group_id = group_id(group)?;
    let seats = seats(group)?;
    if let Some(reason) = std::iter::once(group)
        .chain(seats.iter())
        .flat_map(|row| [&row["reason"], &row["error"]])
        .filter_map(Value::as_str)
        .find(|reason| crate::native_review_verdict::seat_refusal(reason))
    {
        return Err(reason.to_owned());
    }
    let replacement = group["replaced_run"].is_string()
        || seats.iter().any(|seat| {
            seat["plan"]["reasons"].as_array().is_some_and(|reasons| {
                reasons
                    .iter()
                    .any(|reason| reason == "smart_review_weak_pair")
            })
        });
    if group["incomplete"] == true
        || group["joined_review_required"] == true
        || group["unstarted_groups"].as_u64().unwrap_or_default() > 0
        || group["pending_replacement"] == true
        || (replacement && seats.len() != 2)
    {
        return Err("review seat group did not return complete coverage".into());
    }
    if let Some(weak) = seats
        .iter()
        .find_map(|seat| crate::native_review_verdict::finalized_weak_review(seat, head))
    {
        return Ok(weak);
    }

    // Check each seat's reservation and verdict independently of the aggregate verdict.
    let multiple = seats.len() > 1;
    let names = seats
        .iter()
        .flat_map(|seat| {
            [
                &seat["chosen_leg"]["family"],
                &seat["served_family"],
                &seat["served_model"],
            ]
        })
        .filter_map(Value::as_str)
        .chain(writers.iter().map(String::as_str))
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let table = keeper_family_table(&names, python)?;
    let canonical = &table.canonical;
    let writers: BTreeSet<_> = writers
        .iter()
        .filter_map(|family| canonical.get(family))
        .collect();
    let mut seen_assignments = BTreeSet::new();
    let mut seen_reviewers = BTreeSet::new();
    let mut verdicts = Vec::new();
    for seat in seats {
        if seat["status"] != "completed" || seat["role"] != "review" || seat["exit_code"] != 0 {
            return Err(format!("review seat {} did not complete", seat["run_id"]));
        }
        let leg = &seat["chosen_leg"];
        let leg_id = leg["id"].as_str().ok_or("review seat has no chosen leg")?;
        let family = leg["family"]
            .as_str()
            .and_then(|family| canonical.get(family))
            .ok_or("review seat has no family")?;
        if writers.contains(family) || !seen_assignments.insert(family) {
            return Err("review seat family is excluded or duplicated".into());
        }
        if !seat["plan"]["legs"]
            .as_array()
            .is_some_and(|eligible| eligible.contains(leg))
        {
            return Err("review seat chose a leg outside its recorded route".into());
        }
        let coverage = seat["plan"]["seat_coverage"]
            .as_array()
            .and_then(|slots| slots.iter().find(|slot| slot["seat_group"] == group_id));
        if let Some(slot) = coverage {
            if slot["leg"] != leg_id
                || slot["keeper_family"] != family.as_str()
                || !slot["eligible_families"]
                    .as_array()
                    .is_some_and(|eligible| eligible.contains(&json!(family)))
            {
                return Err("review seat is outside its assigned family reservation".into());
            }
        } else if seat["plan"]["seat_coverage"]
            .as_array()
            .is_some_and(|slots| slots.iter().any(|slot| slot["seat_group"].is_string()))
        {
            return Err("review seat belongs to a different group".into());
        }
        let served = seat["served_family"].as_str().filter(|name| {
            !name.trim().is_empty() && !name.trim().eq_ignore_ascii_case("unwitnessed")
        });
        let served = served
            .map(|name| {
                canonical
                    .get(name)
                    .filter(|family| table.registered.contains(*family))
                    .ok_or("review seat has an unknown served family")
            })
            .transpose()?;
        let served_model = seat["served_model"]
            .as_str()
            .and_then(|name| canonical.get(name))
            .filter(|family| !family.is_empty() && family.as_str() != "unwitnessed");
        if served.is_some_and(|served| writers.contains(served)) {
            return Err("review seat served family is a writer family".into());
        }
        if served_model.is_some_and(|model| writers.contains(model)) {
            return Err("review seat served model belongs to a writer family".into());
        }
        if let (Some(served), Some(model)) = (served, served_model) {
            if served != model {
                return Err(
                    "review seat served family differs from its served model family".into(),
                );
            }
        }
        // A model witness also identifies the reviewer when the family field is absent.
        let reviewer = served.or(served_model).unwrap_or(family);
        if !seen_reviewers.insert(reviewer) {
            return Err(format!("review seats share reviewer family {reviewer}"));
        }
        let mut result = review_record_verdict(state, seat, head, paths, Some(leg_id))?;
        result["served_family"] = seat["served_family"].clone();
        result["served_model"] = seat["served_model"].clone();
        // Without a served-family witness, the eligible reservation supplies the family.
        result["witness_kind"] = if served.is_some() {
            seat["witness_kind"].clone()
        } else {
            json!("unwitnessed")
        };
        if let Some(served) = served.filter(|served| *served != family) {
            result["family_note"] =
                json!(format!("review seat assigned to {family} served {served}"));
        }
        verdicts.push(result);
    }
    let outcome = if verdicts
        .iter()
        .any(|result| result["verdict"] == "REQUEST_CHANGES")
    {
        "REQUEST_CHANGES"
    } else if verdicts.iter().all(|result| result["verdict"] == "ACCEPT") {
        "ACCEPT"
    } else {
        "no_verdict"
    };
    let mut text = verdicts
        .iter()
        .map(|result| {
            format!(
                "Review seat {} ({})\n{}",
                result["run_id"],
                result["leg"],
                result["text"].as_str().unwrap_or_default().trim_end()
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    if multiple {
        text.push_str(&format!("\n\nHEAD: {head}\nVERDICT: {outcome}\n"));
    } else {
        text = verdicts[0]["text"].as_str().unwrap_or_default().to_owned();
    }
    let mut result = verdicts[0].clone();
    result["verdict"] = json!(outcome);
    result["text"] = json!(text);
    result["tested"] = json!(verdicts.iter().all(|seat| seat["tested"] == true));
    result["seat_group"] = json!(group_id);
    result["seat_run_ids"] = json!(ids);
    if let Some(replaced) = group["replaced_run"].as_str() {
        if !valid_run_id(replaced) || ids.iter().any(|id| id == replaced) {
            return Err("invalid replaced review seat".into());
        }
        result["replaced_run"] = json!(replaced);
    }
    result["seats"] = json!(verdicts);
    if outcome != "ACCEPT" {
        result.as_object_mut().unwrap().remove("accepted_at");
    }
    if outcome == "no_verdict" {
        result["status"] = json!("no_verdict");
        result["reason"] = json!("review seat group did not produce enough verdicts");
    } else {
        let fields = result.as_object_mut().unwrap();
        fields.remove("status");
        fields.remove("reason");
    }
    Ok(result)
}

#[cfg(test)]
#[path = "native_writer_review_group_tests.rs"]
mod tests;
