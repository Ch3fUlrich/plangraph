//! Admit, persist and reconcile the attempts of each planned review part.
use crate::{
    errors::ToolError,
    launch::LaunchSpec,
    placement::{parameter, Args},
    review_part_scope::{PartDispatch, ScopePlan},
    review_split::{
        admit_group, aggregate_group_seats, save_seat_group, seat_verdict, SeatVerdict,
    },
    runs::Runs,
};
use pg_worker_core::{
    lockfile::try_lock,
    review_split::digest,
    run::{
        record::{new_job_id, new_run_id},
        record_io::atomic_write_private,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    path::Path,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const HEDGE_SECONDS: u64 = 25 * 60;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Attempt {
    id: String,
    dispatched: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    failure: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Saved {
    attempts: Vec<Vec<Attempt>>,
}

impl Saved {
    fn load(path: &Path, total: usize) -> Result<Self, ToolError> {
        match std::fs::read(path) {
            Ok(bytes) => {
                let saved: Self = serde_json::from_slice(&bytes)
                    .map_err(|_| parameter("review part state is unreadable"))?;
                if saved.attempts.len() != total
                    || !saved
                        .attempts
                        .iter()
                        .flatten()
                        .all(|attempt| pg_worker_core::run::record::valid_run_id(&attempt.id))
                {
                    return Err(parameter("review part state differs from manifest"));
                }
                Ok(saved)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self {
                attempts: vec![vec![]; total],
            }),
            Err(_) => Err(parameter("review part state is unavailable")),
        }
    }

    fn save(&self, path: &Path) -> Result<(), ToolError> {
        atomic_write_private(
            path,
            &serde_json::to_vec(self).expect("review attempt state serializes"),
        )
        .map_err(|_| parameter("could not save review part attempts"))
    }
}

fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn missing_scope(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    [
        "could not read the diff",
        "couldn't read the diff",
        "could not access the diff",
        "no diff was provided",
        "diff was unavailable",
        "could not run any tools",
        "all tool calls were refused",
        "could not see the diff",
    ]
    .iter()
    .any(|message| text.contains(message))
}

fn usable_verdict(state: &Path, record: &Value) -> bool {
    match seat_verdict(state, record) {
        SeatVerdict::Pass => true,
        SeatVerdict::RequestChanges => {
            let tail = record["stdout_tail"].as_str().unwrap_or("");
            !missing_scope(tail)
                && !crate::review_artifacts::review_text(state, record)
                    .is_ok_and(|text| missing_scope(&text))
        }
        _ => false,
    }
}

fn inspect(state: &Path, attempts: &[Attempt]) -> (Option<Value>, Option<u64>, Option<Value>) {
    let mut best: Option<Value> = None;
    let mut active_since = None;
    let mut latest = None;
    for attempt in attempts {
        let Ok(record) = crate::records::read_record(state, &json!(attempt.id)) else {
            // A reserved ID without a saved record was interrupted before launch.
            continue;
        };
        latest = Some(record.clone());
        if !crate::runs::terminal(&record) {
            active_since = Some(attempt.dispatched);
        } else if usable_verdict(state, &record)
            && best.as_ref().is_none_or(|prior| {
                record["ended"].as_f64().unwrap_or_default()
                    < prior["ended"].as_f64().unwrap_or_default()
            })
        {
            best = Some(record);
        }
    }
    (best, active_since, latest)
}

fn needs_attempt(count: usize, limit: usize, active_since: Option<u64>, now: u64) -> bool {
    count < limit && active_since.is_none_or(|since| now.saturating_sub(since) >= HEDGE_SECONDS)
}

/// Execute one family slot of a manifest under the spawner's normal admission policy.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run(
    runs: &Runs,
    state: &Path,
    args: &Args,
    host: &str,
    role: &Value,
    route: &Value,
    leg: &Value,
    cwd: &Path,
    dry: bool,
    scopes: &ScopePlan,
    launch: &mut impl FnMut(&Path, &Value) -> Result<LaunchSpec, ToolError>,
) -> Result<Value, ToolError> {
    let manifest = &scopes.plan.manifest;
    let manifest_digest = manifest.digest();
    let key = digest(
        &serde_json::to_vec(&json!([
            manifest_digest,
            leg["id"],
            args["card"],
            args["prompt"],
            args.get("review_of"),
            dry
        ]))
        .expect("review dispatch identity serializes"),
    );
    let group = format!("seats-{}", &key[..32]);
    let directory = state.join("review-parts");
    std::fs::create_dir_all(&directory)
        .map_err(|_| parameter("review part state directory unavailable"))?;
    let _lock = try_lock(&directory.join(format!("{key}.lock")))
        .map_err(|_| parameter("review part lock unavailable"))?
        .ok_or_else(|| parameter("this review part group is already dispatching"))?;
    let path = directory.join(format!("{key}.json"));
    let reused: Vec<_> = scopes
        .reused
        .iter()
        .filter(|proof| proof["record"]["served_family"] == leg["family"])
        .collect();
    let reused_at = |index| {
        reused
            .iter()
            .find(|proof| proof["index"] == json!(index + 1usize))
            .map(|proof| &proof["record"])
    };
    let total = manifest.parts.len();
    let mut saved = Saved::load(&path, total)?;
    let deadline = Instant::now() + crate::runs::wait_duration(args.get("wait_seconds"));
    let mut held = Vec::new();
    let mut admitted = 0;
    let mut first_pass = true;
    let mut records;
    loop {
        records = Vec::with_capacity(total);
        let mut complete = true;
        for index in 0..total {
            if let Some(record) = reused_at(index) {
                records.push(record.clone());
                continue;
            }
            let attempts = &saved.attempts[index];
            let (accepted, active, _) = inspect(state, attempts);
            if let Some(record) = accepted {
                records.push(record);
                continue;
            }
            if let Some(attempt) = attempts.last().filter(|_| dry) {
                records.push(crate::records::read_record(state, &json!(attempt.id))?);
                continue;
            }
            let exhausted = attempts.len() >= scopes.limits.max_attempts_per_part;
            complete &= exhausted && active.is_none();
            if !needs_attempt(
                attempts.len(),
                scopes.limits.max_attempts_per_part,
                active,
                unix_seconds(),
            ) {
                continue;
            }
            if !first_pass && Instant::now() >= deadline {
                continue;
            }
            let (id, job) = (new_run_id(), new_job_id());
            let existing = admitted == 0 && args.contains_key(crate::seat_admission::TOKEN_FIELD);
            let reservation_index = if existing { 1 } else { 2 };
            let child = admit_group(
                state,
                route,
                reservation_index,
                dry,
                args,
                &mut held,
                &mut crate::seat_admission::Fixed(route.clone()),
            )?;
            admitted += 1;
            saved.attempts[index].push(Attempt {
                id: id.clone(),
                dispatched: unix_seconds(),
                failure: None,
            });
            saved.save(&path)?;
            let part = PartDispatch {
                group: &group,
                manifest,
                digest: &manifest_digest,
                index,
                bytes: &scopes.plan.patches[index],
                inline: scopes.inline,
            };
            let result = start(
                runs, state, child, host, role, route, leg, cwd, dry, &id, &job, &part, launch,
            );
            if dry {
                records.push(result?);
            } else if let Err(error) = result {
                let message = error.into_error_data().message.into_owned();
                eprintln!("review part {} attempt {id}: {message}", index + 1);
                saved.attempts[index]
                    .last_mut()
                    .expect("attempt was saved")
                    .failure = Some(message);
                saved.save(&path)?;
            }
        }
        if dry || complete || Instant::now() >= deadline {
            break;
        }
        first_pass = false;
        std::thread::sleep(Duration::from_millis(100));
    }
    let mut usable = records.len();
    if !dry {
        usable = 0;
        records = saved
            .attempts
            .iter()
            .enumerate()
            .filter_map(|(index, attempts)| {
                if let Some(record) = reused_at(index) {
                    usable += 1;
                    return Some(record.clone());
                }
                let (verdict, _, latest) = inspect(state, attempts);
                usable += usize::from(verdict.is_some());
                verdict.or(latest)
            })
            .collect();
    }
    let mut envelope = aggregate_group_seats(state, &group, &records, dry);
    envelope["manifest"] = json!(manifest);
    envelope["manifest_digest"] = json!(manifest_digest);
    envelope["part_attempts"] = json!(saved.attempts);
    envelope["reused"] = json!(reused);
    // Only a consumer that joins every independently served family may accept this head.
    if !dry {
        envelope["passed"] = json!(false);
        if usable != total || envelope["verdict"] == "PASS" {
            if envelope["verdict"] != "REQUEST_CHANGES" {
                envelope["verdict"] = json!("FAIL");
            }
            if usable != total {
                envelope["incomplete"] = json!(true);
                envelope["unstarted_groups"] = json!(total - records.len());
                if records.len() < total {
                    envelope["status"] = json!("failed");
                }
            }
            let reason = saved
                .attempts
                .iter()
                .flatten()
                .rev()
                .find_map(|attempt| attempt.failure.as_deref())
                .unwrap_or(if usable == total {
                    "review_parts_need_family_join"
                } else {
                    "review_parts_incomplete"
                });
            envelope["reason"] = json!(reason);
        }
    }
    save_seat_group(state, &envelope)?;
    Ok(envelope)
}

#[allow(clippy::too_many_arguments)]
fn start(
    runs: &Runs,
    state: &Path,
    mut child: Args,
    host: &str,
    role: &Value,
    route: &Value,
    leg: &Value,
    cwd: &Path,
    dry: bool,
    id: &str,
    job: &str,
    part: &PartDispatch<'_>,
    launch: &mut impl FnMut(&Path, &Value) -> Result<LaunchSpec, ToolError>,
) -> Result<Value, ToolError> {
    child.insert("no_fallthrough".into(), json!(true));
    let reference = &mut child["card"]["diff_ref"];
    reference["paths"] = json!(part.manifest.parts[part.index].paths);
    if reference["repo_id"].is_string() {
        reference["base_sha"] = json!(part.manifest.base);
        reference["head_sha"] = json!(part.manifest.head);
    } else {
        reference["base"] = json!(part.manifest.base);
        reference["head"] = json!(part.manifest.head);
    }
    let mut spec = launch(
        state,
        &json!({
            "run_id":id, "job_id":job, "role":role, "dry_run":dry, "leg":leg,
            "writer_families":child.get("writer_families").cloned().unwrap_or(json!([])),
            "review_of":child.get("review_of"), "prompt":child["prompt"],
            "card":crate::review_part_scope::adapter_card(&child["card"]), "cwd":cwd, "state":state
        }),
    )?;
    let dispatch = crate::prompt::prepare_part_launch(&child, leg, &mut spec, dry)?;
    runs.start_prepared(
        state,
        &child,
        host,
        role,
        route,
        leg,
        id,
        job,
        spec,
        dispatch.as_ref(),
        &json!({}),
        dry,
        Some(part),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_verdict_reseats_only_its_part() {
        let now = 10_000;
        assert!(needs_attempt(1, 3, None, now));
        assert!(!needs_attempt(1, 3, Some(now - HEDGE_SECONDS + 1), now));
        assert!(needs_attempt(1, 3, Some(now - HEDGE_SECONDS), now));
        assert!(!needs_attempt(3, 3, None, now));
        assert!(missing_scope(
            "Could not read the diff.\nVERDICT: REQUEST_CHANGES"
        ));
        assert!(!missing_scope(
            "HIGH src/lib.rs:1 - wrong caller\nVERDICT: REQUEST_CHANGES"
        ));
    }
}
