//! Sample three full reviews for comparison without putting them in acceptance.
use crate::{placement::Args, runs::Runs};
use pg_worker_core::{lockfile::try_lock, run::record_io::atomic_write_private};
use serde_json::{json, Value};
use std::{fs, path::Path};

/// Start a comparison only after the split result is ready and a seat is immediately available.
pub(crate) fn start(
    state: &Path,
    args: &Args,
    host: &str,
    runs: &Runs,
    route: &Value,
    group: &Value,
) {
    let Some(head) = group["manifest"]["head"]
        .as_str()
        .filter(|head| pg_worker_core::lane_delete::valid_sha(head))
    else {
        return;
    };
    if args.get("dry_run") == Some(&json!(true)) {
        return;
    }
    let directory = state.join("review-parts");
    let Ok(Some(_lock)) = try_lock(&directory.join("shadow.lock")) else {
        return;
    };
    let marker = directory.join(format!("shadow-{head}.json"));
    if marker.exists() {
        return;
    }
    let Ok(entries) = fs::read_dir(&directory) else {
        return;
    };
    let count = entries
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("shadow-"))
        .count();
    if count >= 3 {
        return;
    }
    let leg = &route["first_leg"];
    let leg_id = leg["id"].as_str().unwrap_or("");
    if leg["tool_mode"] != "tools" || !route["seat_admission"]["legs"][leg_id].is_number() {
        return;
    }
    let Ok(slot) = crate::seat_admission::reserve_now(state, leg, &route["seat_admission"]) else {
        return;
    };
    if atomic_write_private(
        &marker,
        json!({"head":head,"leg":leg["id"]}).to_string().as_bytes(),
    )
    .is_err()
    {
        return;
    }
    let mut shadow = args.clone();
    shadow["card"]["review_shadow_for"] = json!(head);
    shadow["card"]["review_parts"] = json!(false);
    let prompt = args["prompt"].as_str().unwrap_or("").replace(
        "Review your part of train replay",
        "Review the complete train replay",
    );
    shadow.insert(
        "prompt".into(),
        json!(format!(
            "Full-diff comparison. Inspect the complete pinned comparison.\n\n{prompt}"
        )),
    );
    shadow.insert("no_fallthrough".into(), json!(true));
    shadow.insert("wait_seconds".into(), json!(3600));
    if let Some(slot) = &slot {
        shadow.insert(
            crate::seat_admission::TOKEN_FIELD.into(),
            json!(slot.token()),
        );
    }
    let runs = Runs {
        supervisor: runs.supervisor.clone(),
        jobs: runs.jobs.clone(),
    };
    let (state, host, route) = (state.to_owned(), host.to_owned(), route.clone());
    std::thread::spawn(move || {
        let _slot = slot;
        if let Err(error) = runs.spawn(&state, &shadow, &host, json!("review"), route) {
            eprintln!(
                "review comparison failed: {}",
                error.into_error_data().message
            );
        }
    });
}
