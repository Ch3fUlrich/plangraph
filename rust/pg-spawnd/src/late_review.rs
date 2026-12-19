//! The native review run can finish after its caller's wait ends.
use crate::native_writer_host::{review_group, review_route};
use pg_worker_core::{
    review_completion::{self, GRACE_SECONDS},
    run::{
        finalize::now,
        record::valid_run_id,
        record_io::{atomic_write_private, ensure_private_dir},
    },
    writer_families::ReviewPython,
};
use serde_json::{json, Value};
use std::{fs, path::Path, time::Duration};

pub(crate) fn live(record: &Value) -> bool {
    record["status"]
        .as_str()
        .is_some_and(review_completion::live)
}

pub(crate) fn save_pending(path: &Path, request: &Value) -> Result<(), String> {
    atomic_write_private(path, request.to_string().as_bytes()).map_err(|e| e.to_string())
}

fn read_pending(path: &Path) -> Result<Option<Value>, String> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| e.to_string()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

/// Serialize receipt changes, using the writer's remaining budget when it owns the call.
fn receipt_lock(pending: &Path, deadline: Option<f64>) -> Result<fs::File, String> {
    let dir = pending.parent().ok_or("late review directory missing")?;
    ensure_private_dir(dir).map_err(|e| e.to_string())?;
    let lock = fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(pending.with_extension("lock"))
        .map_err(|e| e.to_string())?;
    let Some(deadline) = deadline else {
        lock.lock().map_err(|error| error.to_string())?;
        return Ok(lock);
    };
    loop {
        let remaining = review_route::remaining(deadline)?;
        match lock.try_lock() {
            Ok(()) => return Ok(lock),
            Err(fs::TryLockError::WouldBlock) => {
                std::thread::sleep(remaining.min(Duration::from_millis(25)));
            }
            Err(fs::TryLockError::Error(error)) => return Err(error.to_string()),
        }
    }
}

fn remove(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.to_string()),
    }
}

/// Recover a prior exact-head receipt within the current review phase's deadline.
#[cfg(test)]
pub(crate) fn recover_before(
    state: &Path,
    pending: &Path,
    head: &str,
    deadline: f64,
) -> Result<Option<Value>, String> {
    recover_with_python(state, pending, head, None, deadline)
}

/// Recover a pending review with the writer's checked interpreter pin and deadline.
pub(crate) fn recover_with_python(
    state: &Path,
    pending: &Path,
    head: &str,
    python: Option<&ReviewPython>,
    deadline: f64,
) -> Result<Option<Value>, String> {
    let _lock = receipt_lock(pending, Some(deadline))?;
    let ready = pending.with_extension("ready.json");
    if let Some(result) = read_pending(&ready)? {
        if result["head"] != head {
            return Err("late review head mismatch".into());
        }
        remove(pending)?;
        remove(&ready)?;
        return Ok(Some(result));
    }
    let Some(mut request) = read_pending(pending)? else {
        return Ok(None);
    };
    if request["head"] != head {
        return Err("late review head mismatch".into());
    }
    request
        .as_object_mut()
        .ok_or("invalid late review request")?
        .remove("review_python");
    if let Some(python) = python {
        request["review_python"] = json!(python);
    }
    let record = match read_run(state, &request, deadline) {
        Ok(record) => record,
        Err(error)
            if error.starts_with("review_deadline:")
                || error.starts_with("review_interpreter_unavailable:") =>
        {
            return Err(error)
        }
        Err(_) => {
            discard(state, pending, &request)?;
            return Ok(None);
        }
    };
    if response_live(&record) {
        return Ok(Some(pending_result(&request)));
    }
    finish_pending(state, pending, &request, &record, None)
}

fn response_live(record: &Value) -> bool {
    if record["seat_group"].is_string() {
        review_group::live(record)
    } else {
        live(record)
    }
}

/// Read a seat record or refresh a remote group within the remaining review budget.
fn read_run(state: &Path, request: &Value, deadline: f64) -> Result<Value, String> {
    if !request["group"].is_null() {
        let python = pending_python(request)?;
        return review_group::reload(
            state,
            &request["group"],
            request["head"].as_str().ok_or("late review head missing")?,
            &python,
            deadline,
        );
    }
    let record = crate::records::read_record(state, &request["run_id"])
        .map_err(|e| e.into_error_data().message.into_owned())?;
    if record["run_id"] != request["run_id"] {
        return Err("late review run id mismatch".into());
    }
    Ok(record)
}

/// Reuse the private interpreter pin from a saved late review request.
fn pending_python(request: &Value) -> Result<impl Fn() -> std::process::Command + '_, String> {
    let python = match request.get("review_python") {
        Some(value) => {
            let pin = ReviewPython::from_saved(value)
                .map_err(|reason| format!("review_interpreter_unavailable: {reason}"))?;
            Some(pin)
        }
        None if cfg!(test) => None,
        None => return Err("review_interpreter_unavailable: late review pin missing".into()),
    };
    Ok(move || {
        python.as_ref().map_or_else(
            || {
                pg_worker_core::writer_families::python_command(
                    request["python_src"].as_str().map(Path::new),
                )
            },
            ReviewPython::command,
        )
    })
}

pub(crate) fn pending_result(request: &Value) -> Value {
    json!({
        "status":"review_running","head":request["head"],"run_id":request["run_id"],
        "expected_end":request["expected_end"],
        "reason":format!("review_running: {} expected end {} (Unix time)",
            request["run_id"], request["expected_end"])
    })
}

fn publish(
    state: &Path,
    pending: &Path,
    request: &Value,
    record: &Value,
) -> Result<Option<Value>, String> {
    let head = request["head"].as_str().ok_or("late review head missing")?;
    let paths = serde_json::from_value::<Vec<String>>(request["changed_paths"].clone())
        .map_err(|e| e.to_string())?;
    let mut result = if !request["group"].is_null() {
        if response_live(record) {
            return Ok(None);
        }
        let writers = serde_json::from_value::<Vec<String>>(request["writer_families"].clone())
            .map_err(|e| e.to_string())?;
        review_group::verdict_with_python(
            state,
            record,
            head,
            &paths,
            &writers,
            &pending_python(request)?,
        )?
    } else {
        if request["run_id"] != record["run_id"] {
            return Err("late review run id mismatch".into());
        }
        if record["status"] != "completed" {
            return Ok(crate::native_review_verdict::finalized_weak_review(
                record, head,
            ));
        }
        crate::native_writer_host::review_record_verdict(
            state,
            record,
            head,
            &paths,
            request["expected_leg"].as_str(),
        )?
    };
    let text = result["text"].as_str().unwrap_or_default();
    let file = pending.with_extension("txt");
    let artifact = if result["verdict"] == "no_verdict" {
        format!("{}\n\nVERDICT: NO_VERDICT\n", text.trim_end())
    } else {
        format!("HEAD: {head}\n{text}")
    };
    atomic_write_private(&file, artifact.as_bytes()).map_err(|e| e.to_string())?;
    result["path"] = json!(file);
    Ok(Some(result))
}

fn finish_pending(
    state: &Path,
    pending: &Path,
    request: &Value,
    record: &Value,
    ready: Option<&Path>,
) -> Result<Option<Value>, String> {
    // Unusable evidence must not prevent a fresh run for this head.
    let result = publish(state, pending, request, record).unwrap_or(None);
    if let (Some(result), Some(ready)) = (&result, ready) {
        save_pending(ready, result)?;
    }
    discard(state, pending, request)?;
    Ok(result)
}

fn discard(state: &Path, pending: &Path, request: &Value) -> Result<(), String> {
    remove(pending)?;
    clean_checkout(state, pending, request);
    Ok(())
}

/// Retire the receipt-owned checkout through the shared cleanup policy and journal.
fn clean_checkout(state: &Path, pending: &Path, request: &Value) {
    if let Some(checkout) = request["checkout"].as_str().map(Path::new).filter(|p| {
        p.parent() == pending.parent()
            && p.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|n| n.starts_with("checkout-"))
    }) {
        let owner = request["repo"]
            .as_str()
            .map(Path::new)
            .filter(|path| path.is_absolute());
        let _ = pg_worker_core::cleanup_policy::remove(
            checkout,
            owner,
            Some(state),
            "late-review-checkout",
            || fs::remove_dir_all(checkout),
        );
    }
}

/// Start a local finisher with no inherited pipes, so the review CLI can return the receipt.
pub(crate) fn start(state: &Path, pending: &Path) -> Result<(), String> {
    review_completion::start([
        "finish-late-review".as_ref(),
        state.as_os_str(),
        pending.as_os_str(),
    ])
    .map_err(|e| e.to_string())
}

/// Finish a detached review within the seat's deadline plus its record-settling grace.
pub(crate) fn execute(args: Vec<String>) -> Result<(), String> {
    let [state, pending] = args.as_slice() else {
        return Err("finish-late-review needs a state path and pending receipt".into());
    };
    let (state, pending) = (Path::new(state), Path::new(pending));
    let Some(saved) = read_pending(pending)? else {
        return Ok(());
    };
    let mut request = saved.clone();
    request
        .as_object_mut()
        .ok_or("invalid late review request")?
        .remove("review_python");
    if request["group"].is_object() {
        bind_finisher_interpreter(state, &mut request)?;
    }
    if !request["run_id"].as_str().is_some_and(valid_run_id) {
        return Err("invalid late review run id".into());
    }
    let expected_end = request["expected_end"]
        .as_f64()
        .filter(|n| n.is_finite())
        .ok_or("late review deadline missing")?;
    let deadline = expected_end + GRACE_SECONDS;
    loop {
        {
            let _lock = receipt_lock(pending, None)?;
            if read_pending(pending)?.as_ref() != Some(&saved) {
                return Ok(());
            }
            let record = match read_run(state, &request, deadline) {
                Ok(record) => record,
                Err(error) => {
                    discard(state, pending, &request)?;
                    return Err(error);
                }
            };
            if !response_live(&record) {
                let ready = pending.with_extension("ready.json");
                return finish_pending(state, pending, &request, &record, Some(&ready)).map(|_| ());
            }
            // Allow the run record to settle after the card deadline.
            if now() >= deadline {
                remove(pending)?;
                return Err("late review did not reach terminal status".into());
            }
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

/// Bind a finisher to the private writer record instead of executing a path from its request.
fn bind_finisher_interpreter(state: &Path, request: &mut Value) -> Result<(), String> {
    let id = request["writer_run_id"]
        .as_str()
        .filter(|id| valid_run_id(id));
    let Some(id) = id else {
        return if cfg!(test) {
            Ok(())
        } else {
            Err("review_interpreter_unavailable: late review writer is missing".into())
        };
    };
    let directory = pg_worker_core::run::record::run_dir(state, id)
        .map_err(|_| "review_interpreter_unavailable: invalid late review writer")?;
    let writer = crate::records::read_record_file(&directory.join("record.json"))
        .map_err(|error| error.into_error_data().message.into_owned())?;
    if writer["run_kind"] != "native-codex"
        || writer["run_id"] != id
        || [
            &writer["review_ready"]["head"],
            &writer["fast_checks"]["head"],
            &writer["final_head"],
        ]
        .iter()
        .all(|head| *head != &request["head"])
    {
        return Err(
            "review_interpreter_unavailable: late review differs from the writer record".into(),
        );
    }
    let repo = writer["repo"]
        .as_str()
        .map(Path::new)
        .ok_or("review_interpreter_unavailable: late review writer checkout missing")?;
    let tools = writer["tool_path"]
        .as_str()
        .ok_or("review_interpreter_unavailable: late review writer tool PATH missing")?;
    let python = super::native_writer_host::admit_review_python(&writer, repo, tools, state, id)
        .map_err(|reason| format!("review_interpreter_unavailable: {reason}"))?;
    request["review_python"] = json!(python);
    Ok(())
}

#[cfg(test)]
#[path = "late_review_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "late_review_group_tests.rs"]
mod group_tests;
