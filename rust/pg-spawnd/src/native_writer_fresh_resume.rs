//! Start a separate owner-local writer from an ended run's durable commit.
use super::{cargo_admission, continuation_prompt, mark_process, read_record, recovery_head, Host};
use crate::native_writer::{self, Driver};
use pg_worker_core::run::{record::new_run_id, record::run_dir, record_io::atomic_write_private};
use serde_json::{json, Value};
use std::{fs, path::Path};

#[path = "native_writer_resume_artifacts.rs"]
mod artifacts;

/// Reuse the verified card and session while keeping the source run record immutable.
pub(super) fn run(state: &Path, source: &str, prompt: Option<&Path>) -> Result<Value, String> {
    let directory = run_dir(state, source).map_err(|_| "unknown run id")?;
    let path = directory.join("record.json");
    let _source = crate::writer_control::supervisor_guard(&path)?;
    let prior = read_record(&path)?;
    if let Some(reason) = prior["gitconfig_gate_failure"].as_str() {
        return Err(reason.to_owned());
    }
    #[cfg(target_os = "linux")]
    crate::native_writer_host::batch_steps::check_legacy(&prior)?;
    crate::writer_control::require_clear_recovery(&prior)?;
    if prior["run_id"] != source
        || prior["run_kind"] != "native-codex"
        || prior["role"] != "implement"
    {
        return Err("resume requires an ended native writer".into());
    }
    if prior["host"].as_str().is_none_or(str::is_empty) {
        return Err("resume missing host".into());
    }
    if prior["overflow_remote"] == true || prior["origin_receipt"] == true {
        return Err("resume must run on the native writer's owning host".into());
    }
    if !prior["ended"].is_number() || !pg_worker_core::run_finished(&prior).unwrap_or(false) {
        return Err("native writer has no safely ended run to resume".into());
    }
    if let Some(reason) = native_writer::rounds::resume_stop(&prior) {
        return Err(format!(
            "{reason}: native writer stopped by the batch ledger"
        ));
    }
    let head = recovery_head(&prior)?;
    let base = prior["base_sha"]
        .as_str()
        .filter(|value| !value.is_empty())
        .unwrap_or(head);
    for (name, sha) in [("final_head", head), ("base_sha", base)] {
        if sha.len() != 40 || !sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(format!("resume invalid {name}"));
        }
    }
    let prompt = continuation_prompt(prompt)?;
    let mut request = crate::native_writer_scope::read_verified_request(
        &prior,
        &directory.join("native-request.json"),
    )?;
    if request["record"]["run_id"] != source || request["record"]["host"] != prior["host"] {
        return Err("native request belongs to another writer".into());
    }
    let repo = Path::new(prior["repo"].as_str().ok_or("resume missing repo")?);
    let id = new_run_id();
    let destination = run_dir(state, &id).map_err(|error| error.to_string())?;
    let record_path = destination.join("record.json");
    let checkout = pg_worker_core::work_disks::repository_directory(
        repo,
        pg_worker_core::work_disks::CheckoutKind::Runs,
    )
    .map_err(|error| error.to_string())?
    .map_or_else(|| destination.join("worktree"), |root| root.join(&id));
    let cargo = cargo_admission(prior.get("cargo_build"), true, &prior)?;
    let mut record = request["record"].clone();
    record["run_id"] = json!(id);
    record["status"] = json!("running");
    record["started"] = json!(pg_worker_core::run::finalize::now());
    record["cwd"] = json!(checkout);
    record["cargo_build"] = json!(cargo);
    let reviews = destination.join("reviews");
    record["review_dir"] = json!(reviews);
    record["base_sha"] = json!(base);
    record["admitted_base_sha"] = json!(base);
    record["base_admitted"] = json!(true);
    record["resume_from"] =
        json!({"run_id":source,"head":head,"status":prior["status"],"ended":prior["ended"]});
    record["session_id"] = prior["session_id"].clone();
    record["item_keys"] = prior["item_keys"].clone();
    record["scope_admissions"] = prior["scope_admissions"].clone();
    pg_spawnd::lane_guard::publish_marker(&request, &mut record);
    if prior["review"]["verdict"] == "REQUEST_CHANGES"
        || prior["writer_fix_round"]["status"] == "running"
    {
        record["review"] = prior["review"].clone();
        record["writer_fix_round"] = prior["writer_fix_round"].clone();
    }
    let previous_brief = artifacts::relocate(
        &mut request,
        &mut record,
        &prior,
        &checkout,
        &reviews,
        &destination,
    )?;
    let status = artifacts::status(&prior, &directory)?;
    request["record_path"] = json!(record_path);
    request["record"] = record.clone();
    let mut host = Host::from_request(&request, &record, record_path.clone())?;
    host.configure(&request)?;
    let brief = previous_brief.unwrap_or_else(|| host.brief.clone());
    record["effort"] = json!(host.effort);
    record["manifest"] = native_writer::manifest(&record, &brief, 0);

    // Inspect the original history before registering or mutating the next worktree.
    let check = |args: &[&str]| {
        crate::native_writer_host::output(host.command("git").arg("-C").arg(repo).args(args))
    };
    check(&["cat-file", "-e", &format!("{head}^{{commit}}")])
        .map_err(|_| "resume head is unavailable")?;
    check(&["merge-base", "--is-ancestor", base, head])
        .map_err(|_| "resume head lacks its admitted base")?;
    let merge_operand = host.saved_merge_operand(source, head)?;
    host.worktree_free()?
        .require(native_writer::DISK_FLOOR_GB)?;
    #[cfg(target_os = "linux")]
    let lane_lock =
        pg_spawnd::lane_launch::reserve_launch(state).map_err(|error| error.to_string())?;
    let keys = pg_spawnd::lane_guard::record_keys(&record)
        .into_iter()
        .collect::<Vec<_>>();
    pg_spawnd::lane_launch::admit_launch(&pg_spawnd::lane_launch::LaunchRequest {
        prompt: request["prompt"].as_str().unwrap_or_default(),
        extra: &keys,
        state,
    })
    .map_err(|error| error.message)?;
    let rounds = continue_rounds(state, &prior, &mut record)?;
    fs::create_dir_all(&destination).map_err(|error| error.to_string())?;
    let _owner = crate::writer_control::supervisor_guard(&record_path)?;
    let _reviews = crate::launch_admission::claim_review_dir(state, &reviews, &id)?;
    crate::native_steer::inherit(&directory, &destination, &prior, &mut record)?;
    request["record"] = record.clone();
    host.create_checkout(head)?;
    host.git(&["update-ref", &host.base_pin(), base])?;
    if let Some(other) = merge_operand {
        host.git(&["update-ref", &host.merge_pin(), &other])?;
    }
    if let Some(status) = status {
        atomic_write_private(&reviews.join("status.txt"), status.as_bytes())
            .map_err(|error| format!("cannot inherit writer status: {error}"))?;
    }
    let request_path = destination.join("native-request.json");
    atomic_write_private(&request_path, request.to_string().as_bytes())
        .map_err(|error| error.to_string())?;
    record["native_request_sha256"] =
        json!(crate::native_writer_scope::read_request(&request_path)?.1);
    activate_record(&mut host, &mut record)?;
    drop(rounds);
    #[cfg(target_os = "linux")]
    drop(lane_lock);

    let session = prior["session_id"]
        .as_str()
        .filter(|value| !value.is_empty());
    let prompt = if session.is_some() {
        prompt
    } else {
        format!("{brief}\n\n{prompt}")
    };
    Ok(native_writer::run_resume(
        &mut host, record, session, &prompt,
    ))
}

/// Bind the new run's artifact paths for both the in-memory writer and the saved record.
fn activate_record(host: &mut Host, record: &mut Value) -> Result<(), String> {
    mark_process(record);
    host.bind_writer_artifact_paths(record);
    host.save(record)
}

/// A fresh owner receives the same artifact paths that the supervisor persisted.
#[cfg(all(test, unix))]
#[test]
fn alpha_regression_fresh_resume_binds_the_writer_artifacts() {
    let fixture = tempfile::tempdir().unwrap();
    let (mut host, _, _) = crate::native_writer_host::sandbox_tests::fixture_host(&fixture);
    fs::create_dir_all(host.record_path.parent().unwrap()).unwrap();
    let mut record = json!({"run_id":host.run_id,"status":"running"});
    activate_record(&mut host, &mut record).unwrap();
    let saved = read_record(&host.record_path).unwrap();
    for (field, name) in [
        ("writer_status_path", "status.txt"),
        ("writer_slices_path", "slices.json"),
    ] {
        assert_eq!(record[field], json!(host.reviews.join(name)));
        assert_eq!(saved[field], record[field]);
    }
}

/// Bind a new owner to the prior run's ledger under the same admission lock.
fn continue_rounds(
    state: &Path,
    prior: &Value,
    record: &mut Value,
) -> Result<Option<crate::round_progress::Admission>, String> {
    if !native_writer::rounds::tracked(prior) {
        return Ok(None);
    }
    let args = json!({"role":"implement","card":{
        "batch_key":prior["batch_key"], "item_key":prior["round_item_key"], "pr":prior["round_pr"],
    }});
    let admission = crate::round_progress::admit_continuation(state, args.as_object().unwrap())
        .map_err(|error| error.into_error_data().message.into_owned())?;
    record
        .as_object_mut()
        .unwrap()
        .extend(admission.fields.as_object().unwrap().clone());
    Ok(Some(admission))
}

/// A bound batch run cannot enter the ordinary fresh-resume path.
#[cfg(all(test, target_os = "linux"))]
#[test]
fn alpha_regression_fresh_resume_refuses_batch_steps_binding() {
    let state = tempfile::tempdir().unwrap();
    let directory = run_dir(state.path(), "run-fixture").unwrap();
    fs::create_dir_all(&directory).unwrap();
    fs::write(
        directory.join("record.json"),
        json!({
            "role":"implement","run_kind":"native-codex","run_id":"run-fixture",
            "status":"failed","ended":3,"batch_steps_file":"fixture-steps.json"
        })
        .to_string(),
    )
    .unwrap();
    let error = run(state.path(), "run-fixture", None).unwrap_err();
    assert!(error.contains("bound to batch-steps"), "{error}");
}
