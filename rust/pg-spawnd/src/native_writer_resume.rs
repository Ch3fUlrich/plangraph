//! Resume a writer from its durable owner-host record.
use super::{cargo_admission, mark_process, native_writer, read_record, Driver, Host};
#[cfg(unix)]
use crate::native_writer_remote_resume as remote_resume;
#[path = "native_writer_fresh_resume.rs"]
mod fresh_resume;
use pg_worker_core::run::record::run_dir;
#[cfg(any(unix, test))]
use serde_json::json;
use serde_json::Value;
use std::{
    io::{Read, Write},
    path::Path,
};

fn read_prompt(path: &Path) -> Result<String, String> {
    let mut text = String::new();
    crate::records::open_record(path)
        .and_then(|file| file.take(1024 * 1024 + 1).read_to_string(&mut text))
        .map_err(|e| format!("resume prompt unreadable: {e}"))?;
    if text.trim().is_empty() || text.len() > 1024 * 1024 {
        return Err("resume prompt must contain between 1 byte and 1 MiB of text".into());
    }
    Ok(text)
}

const CONTINUE_PROMPT: &str = "Continue the saved writer brief from its recorded head. Check your committed work and address any outstanding evidence before ending the turn.";

/// Read the optional operator prompt, or use the native continuation prompt.
fn continuation_prompt(path: Option<&Path>) -> Result<String, String> {
    path.map(read_prompt)
        .unwrap_or_else(|| Ok(CONTINUE_PROMPT.into()))
}

/// Recover the exact commit from an ended run or its admitted base.
fn recovery_head(record: &Value) -> Result<&str, String> {
    record["final_head"]
        .as_str()
        .filter(|value| !value.is_empty())
        .or_else(|| {
            record["base_sha"]
                .as_str()
                .filter(|value| !value.is_empty())
        })
        .ok_or_else(|| "resume missing final_head or base_sha".into())
}

/// The disk stop can leave only a commit, which is sufficient to resume without a prompt file.
#[test]
fn native_resume_uses_saved_head_or_base_and_default_prompt() {
    let mut record =
        json!({"status":"failed","reason":"disk_low","base_sha":"base","final_head":"head"});
    assert_eq!(recovery_head(&record).unwrap(), "head");
    record["final_head"] = Value::Null;
    assert_eq!(recovery_head(&record).unwrap(), "base");
    record["base_sha"] = Value::Null;
    assert_eq!(
        recovery_head(&record).unwrap_err(),
        "resume missing final_head or base_sha"
    );
    assert_eq!(continuation_prompt(None).unwrap(), CONTINUE_PROMPT);
}

/// Send a receipt without cancelling an admitted fix round if the reply is lost.
#[cfg(unix)]
fn acknowledge(output: &mut dyn Write, record: &Value) {
    let _ = writeln!(output, "{}", remote_resume::acknowledged(record));
    let _ = output.flush();
}

/// Resume the saved session once the owning supervisor has ended and its worktree is available.
#[cfg(unix)]
fn reopen(
    state: &Path,
    id: &str,
    resume: &remote_resume::Request,
    output: &mut dyn Write,
) -> Result<Value, String> {
    let directory = run_dir(state, id).map_err(|_| "unknown run id")?;
    let path = directory.join("record.json");
    let _owner = crate::writer_control::supervisor_guard(&path).map_err(|reason| {
        let active = read_record(&path).unwrap_or(Value::Null);
        let lane = active["batch_key"]
            .as_str()
            .or(active["item_key"].as_str())
            .unwrap_or(id);
        let session = active["session_id"].as_str().unwrap_or("unknown");
        let reviewed = active["review"]["head"].as_str().unwrap_or("unknown");
        let current = active["cwd"]
            .as_str()
            .and_then(|cwd| pg_spawnd::head_gate::git(Path::new(cwd), &["rev-parse", "HEAD"]).ok());
        format!(
            "{reason}: lane {lane}, session {session}, reviewed head {reviewed}, actual head {}",
            current.as_deref().unwrap_or("unknown")
        )
    })?;
    let mut record = read_record(&path)?;
    if let Some(reason) = record["gitconfig_gate_failure"].as_str() {
        return Err(reason.to_owned());
    }
    #[cfg(target_os = "linux")]
    super::super::batch_steps::check_legacy(&record)?;
    if record["run_id"] != id
        || record["run_kind"] != "native-codex"
        || record["overflow_remote"] == true
        || record["origin_receipt"] == true
    {
        return Err("resume must run on the native writer's owning host".into());
    }
    crate::writer_control::require_clear_recovery(&record)?;
    if resume.check(id, &record)?.is_some() {
        acknowledge(output, &record);
        return Ok(record);
    }
    if !record["ended"].is_number() || !pg_worker_core::run_finished(&record).unwrap_or(false) {
        return Err("native writer has no safely ended run to resume".into());
    }
    let session = record["session_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if record["host"].as_str().is_none_or(str::is_empty) {
        return Err("resume missing host".into());
    }
    let request_path = directory.join("native-request.json");
    let request = crate::native_writer_scope::read_verified_request(&record, &request_path)?;
    if request["record"]["run_id"] != id {
        return Err("native request belongs to another run".into());
    }
    if request["record"]["host"] != record["host"] {
        return Err("native request belongs to another host".into());
    }
    let mut host = Host::from_request(&request, &record, path)?;
    let _review_dir = crate::launch_admission::claim_review_dir(state, &host.reviews, id)?;
    pg_worker_core::work_copies::existing_run(id, &host.cwd).map_err(|error| error.to_string())?;
    host.configure(&request)?;
    if !host.cwd.is_dir() {
        return Err("native writer worktree is gone".into());
    }
    let head = host.head()?;
    if let Some((session, reviewed)) = session.as_deref().zip(
        record["review"]["head"]
            .as_str()
            .filter(|_| record["review"]["verdict"] == "REQUEST_CHANGES"),
    ) {
        native_writer::verify_round_head(&mut host, &record, session, reviewed)
            .map_err(|(_, reason)| reason)?;
    }
    // Cancellation can stop the supervisor before it records the worktree's HEAD.
    let cancelled_without_head = record["status"] == "cancelled" && record["final_head"].is_null();
    if !cancelled_without_head && recovery_head(&record)? != head {
        return Err("native worktree HEAD differs from the ended run".into());
    }
    let placement = cargo_admission(record.get("cargo_build"), true, &record)?;
    host.worktree_free()?
        .require(native_writer::DISK_FLOOR_GB)?;
    let recheck = resume.recheck;
    if !recheck {
        if let Some(reason) = native_writer::rounds::resume_stop(&record) {
            return Err(format!(
                "{reason}: native writer stopped by the batch ledger"
            ));
        }
    }
    let prompt = match crate::native_writer_scope::admit(
        state,
        &record,
        &resume.add_items,
        resume.decision.as_deref(),
    )? {
        Some(grant) => {
            let prompt = format!(
                "{}\nAuthorized by {}: {}.",
                resume.prompt,
                grant.decision,
                grant.add_items.join(", ")
            );
            crate::native_writer_scope::record_admission(&mut record, &grant);
            prompt
        }
        None => resume.prompt.clone(),
    };
    host.reviews_started = record["reviews"].as_array().map_or(0, Vec::len);
    record["resume_from"] =
        crate::native_writer_host::ledger::resume_receipt(&directory, &record, &json!(head))?;
    record["resume_number"] = json!(native_writer::next_resume_number(&record)?);
    record["status"] = json!("running");
    record["cargo_build"] = json!(placement);
    record["started"] = json!(chrono::Utc::now().timestamp_millis() as f64 / 1000.0);
    record["review_rounds"] = json!(0);
    native_writer::clear_ended(&mut record, native_writer::RESUME_REOPEN_FIELDS);
    if !recheck {
        record.as_object_mut().unwrap().remove("final_head");
    }
    record
        .as_object_mut()
        .unwrap()
        .remove("resume_prompt_sha256");
    resume.remember(&mut record);
    mark_process(&mut record);
    host.save(&record)?;
    acknowledge(output, &record);
    Ok(if recheck {
        native_writer::run_recheck(&mut host, record)
    } else {
        let prompt = if session.is_some() {
            prompt
        } else {
            format!("{}\n\n{prompt}", host.brief)
        };
        native_writer::run_resume(&mut host, record, session.as_deref(), &prompt)
    })
}

#[cfg(unix)]
fn resume_from_stdin(state: &Path, id: &str, output: &mut dyn Write) -> Result<(), String> {
    let result = remote_resume::Request::read(std::io::stdin())
        .and_then(|request| reopen(state, id, &request, output));
    if let Err(error) = result {
        writeln!(output, "{}", remote_resume::refused(id, error)).map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub(crate) fn resume(args: Vec<String>, output: &mut dyn Write) -> Result<(), String> {
    let usage = "usage: pg-spawnd resume RUN_ID [--prompt-file PATH] [--state PATH]";
    let mut args = args.iter().map(String::as_str);
    let id = args.next().ok_or(usage)?;
    if id == "--help" || id == "-h" {
        return writeln!(output, "{usage}").map_err(|e| e.to_string());
    }
    let mut prompt_path = None;
    let mut state = None;
    #[cfg(unix)]
    let mut request_stdin = false;
    while let Some(flag) = args.next() {
        match flag {
            "--prompt-file" if prompt_path.is_none() => {
                prompt_path = Some(args.next().ok_or(usage)?)
            }
            "--state" if state.is_none() => state = Some(args.next().ok_or(usage)?),
            #[cfg(unix)]
            "--request-stdin" if !request_stdin => request_stdin = true,
            _ => return Err(usage.into()),
        }
    }
    let state = crate::state::resolve_state(state, |key| std::env::var_os(key))?;
    #[cfg(unix)]
    if request_stdin {
        if prompt_path.is_some() {
            return Err(usage.into());
        }
        return resume_from_stdin(&state, id, output);
    }
    let prompt = prompt_path.map(Path::new);
    let directory = run_dir(&state, id).map_err(|_| "unknown run id")?;
    let path = directory.join("record.json");
    if !path.exists() {
        return Err("unknown run id".into());
    }
    #[cfg(unix)]
    let record = {
        let prior = read_record(&path)?;
        if let Some(prompt) = prompt.filter(|_| {
            !disk_stop(&prior)
                && prior["session_id"]
                    .as_str()
                    .is_some_and(|session| !session.is_empty())
                && prior["cwd"]
                    .as_str()
                    .is_some_and(|cwd| Path::new(cwd).is_dir())
        }) {
            let request = remote_resume::Request::for_local(&prior, read_prompt(prompt)?)?;
            reopen(&state, id, &request, &mut std::io::sink())?
        } else {
            fresh_resume::run(&state, id, prompt)?
        }
    };
    #[cfg(not(unix))]
    let record = fresh_resume::run(&state, id, prompt)?;
    writeln!(output, "{record}").map_err(|e| e.to_string())?;
    if record["status"] != "completed" {
        return Err(record["reason"]
            .as_str()
            .or_else(|| record["round_stop"].as_str())
            .unwrap_or("native resume failed")
            .into());
    }
    Ok(())
}

/// Recognize both the old bare disk refusal and the current diagnostic.
#[cfg(unix)]
fn disk_stop(record: &Value) -> bool {
    record["reason"]
        .as_str()
        .is_some_and(|reason| reason == "disk_low" || reason.starts_with("disk_low:"))
}

/// A disk refusal with details uses the same fresh path as a bare refusal.
#[cfg(all(test, unix))]
#[test]
fn alpha_regression_detailed_disk_stop_routes_fresh() {
    assert!(disk_stop(&json!({"reason":"disk_low: need more room"})));
    assert!(disk_stop(&json!({"reason":"disk_low"})));
    assert!(!disk_stop(&json!({"reason":"another disk_low error"})));
}
