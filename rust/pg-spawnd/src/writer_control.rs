//! Owner-local, cooperative stop of a native writer at a quiescent boundary.
use pg_worker_core::{lockfile, run::record_io::atomic_write_private};
use serde_json::{json, Value};
use std::{fs, path::Path, process::Command};

#[path = "writer_control_pipeline.rs"]
mod pipeline;
pub(crate) use pipeline::supervisor_guard;
use pipeline::{supervisor_lock, surviving_writer_processes};

pub(crate) const STOPPED: &str = "writer stopped after landing";

fn directory(record: &Path) -> Result<&Path, String> {
    record
        .parent()
        .ok_or_else(|| "writer record needs a run directory".into())
}

fn marker(record: &Path) -> Result<std::path::PathBuf, String> {
    Ok(directory(record)?.join("landing-stop.json"))
}

fn lock(record: &Path) -> Result<Option<lockfile::LockGuard>, String> {
    lockfile::try_lock(&directory(record)?.join("writer-control.lock")).map_err(|e| e.to_string())
}

/// Identify the dedicated CLI bootstrap until its native child publishes its own PID.
#[cfg(target_os = "linux")]
pub(crate) fn bootstrap_identity() -> Option<(u32, u64)> {
    let proc = Path::new("/proc");
    // SAFETY: getppid only reads the calling process's parent identifier.
    let pid = u32::try_from(unsafe { libc::getppid() })
        .ok()
        .filter(|&pid| pid > 1)?;
    let dir = proc.join(pid.to_string());
    let stat = fs::read_to_string(dir.join("stat")).ok()?;
    let (_, group, started) = pg_worker_core::run::group_unix::parse_stat(&stat)?;
    if group != pid {
        return None;
    }
    let command = fs::read(dir.join("cmdline")).ok()?;
    let mut args = command.split(|byte| *byte == 0).skip(1);
    let bootstrap = args.next() == Some(b"-c")
        && args.next().is_some_and(|arg| {
            let marker = b"supervisor.main([\"--supervise\"])";
            arg.windows(marker.len()).any(|word| word == marker)
        });
    (bootstrap && pg_worker_core::run::group_unix::proc_start_time(proc, pid) == Some(started))
        .then_some((pid, started))
}

/// Publish the owner identity before launch setup. A cancelled admission never starts.
pub(crate) fn claim_launch(record: &Path, current: &Value) -> Result<bool, String> {
    use pg_spawnd::record_file::{read_json, ReadError};
    use pg_worker_core::run::{lifecycle, record::run_dir};
    let state = record.ancestors().nth(3).ok_or("missing run state")?;
    let id = current["run_id"].as_str().ok_or("missing run id")?;
    let expected = run_dir(state, id)
        .map_err(|error| error.to_string())?
        .join("record.json");
    if record != expected {
        return Err("native launch record path differs from its run id".into());
    }
    let _guard = lockfile::lock_with_retry(
        &record.with_extension("json.lock"),
        std::time::Duration::from_secs(5),
        &mut rand::rng(),
    )
    .map_err(|error| error.to_string())?;
    let _cancellation = lockfile::lock_with_retry(
        &record.with_file_name("cancel-projection.lock"),
        std::time::Duration::from_secs(5),
        &mut rand::rng(),
    )
    .map_err(|error| error.to_string())?;
    if record.with_file_name("cancelled").exists() {
        return Ok(false);
    }
    match read_json(record) {
        Ok(saved) if saved["run_id"] != id => {
            return Err("native launch record belongs to another run".into());
        }
        Ok(saved) if saved["status"] == "cancelled" => return Ok(false),
        Ok(saved) => require_clear_recovery(&saved)?,
        Err(ReadError::Missing) => {}
        Err(ReadError::Invalid) => return Err("native launch record is unreadable".into()),
    }
    lifecycle::publish(state, record, current).map_err(|error| error.to_string())?;
    Ok(!record.with_file_name("cancelled").exists())
}

/// Keep a stored recovery receipt authoritative until it is resolved.
pub(crate) fn require_clear_recovery(record: &Value) -> Result<(), String> {
    if pg_worker_core::pending_writer_recovery(record) {
        Err("pending uncommitted edits: use pg-spawnd writer-recover RECORD".into())
    } else {
        Ok(())
    }
}

/// Read the cooperative stop marker without keeping the writer mutation lock while waiting.
pub(crate) fn check_stop(record: &Path) -> Result<(), String> {
    if marker(record)?.exists() {
        Err(STOPPED.into())
    } else {
        Ok(())
    }
}

pub(crate) fn mutation_guard(record: &Path) -> Result<lockfile::LockGuard, String> {
    let guard = lock(record)?.ok_or("writer control is checking the worktree")?;
    check_stop(record)?;
    Ok(guard)
}

fn read(path: &Path) -> Result<Value, String> {
    let bytes = fs::read(path).map_err(|_| "writer record unavailable")?;
    serde_json::from_slice(&bytes).map_err(|_| "invalid writer record".into())
}

fn git(root: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .map_err(|_| "cannot run git for writer comparison")?;
    if !output.status.success() {
        return Err(format!("git {} could not prove writer state", args[0]));
    }
    String::from_utf8(output.stdout)
        .map(|s| s.trim_end().into())
        .map_err(|_| "invalid writer Git output".into())
}

fn sha(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn hosted(root: &Path, branch: &str) -> Result<(String, String), String> {
    let refs = git(
        root,
        &["ls-remote", "--refs", "origin", "refs/heads/main", branch],
    )?;
    let find = |wanted| {
        refs.lines()
            .filter_map(|line| line.split_once('\t'))
            .find(|(head, name)| *name == wanted && sha(head))
            .map(|(head, _)| head.to_owned())
            .ok_or("hosted writer branch or main is unavailable")
    };
    Ok((find("refs/heads/main")?, find(branch)?))
}

fn proof(record: &Path, run: &Value, landed: &str) -> Result<Value, String> {
    if run["run_kind"] != "native-codex" || run["overflow_remote"] == true {
        return Err("stop must run on the native writer's owning host".into());
    }
    let session = run["session_id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or("writer has no resumable session")?;
    let cwd = Path::new(run["cwd"].as_str().ok_or("writer worktree unavailable")?);
    let expected = directory(record)?.join("worktree");
    if cwd
        .canonicalize()
        .ok()
        .zip(expected.canonicalize().ok())
        .is_none_or(|(a, b)| a != b)
    {
        return Err("writer record worktree differs from its owner-local worktree".into());
    }
    let request = read(&directory(record)?.join("native-request.json")).ok();
    let branch = run["pushed"]
        .as_str()
        .or_else(|| request.as_ref()?.get("card")?.get("push_ref")?.as_str())
        .filter(|r| r.starts_with("refs/heads/") && *r != "refs/heads/main")
        .ok_or("writer has no hosted branch")?;
    git(cwd, &["check-ref-format", branch])?;
    let clean = || {
        git(cwd, &["status", "--porcelain=v1", "--untracked-files=all"]).and_then(|s| {
            if s.is_empty() {
                Ok(())
            } else {
                Err("writer has uncommitted changes".into())
            }
        })
    };
    clean()?;
    let head = git(cwd, &["rev-parse", "HEAD"])?;
    let (main, remote) = hosted(cwd, branch)?;
    if remote != head {
        return Err("writer has unpushed work or its hosted branch moved".into());
    }
    if git(cwd, &["cat-file", "-e", &format!("{main}^{{commit}}")]).is_err() {
        git(
            cwd,
            &["fetch", "-q", "--no-tags", "origin", "refs/heads/main"],
        )?;
    }
    git(cwd, &["merge-base", "--is-ancestor", landed, &main])
        .map_err(|_| "landing head is not in hosted main")?;
    git(cwd, &["merge-base", "--is-ancestor", &head, landed])
        .map_err(|_| "writer branch is not contained in the landing")?;
    clean()?;
    if git(cwd, &["rev-parse", "HEAD"])? != head || hosted(cwd, branch)? != (main, remote) {
        return Err("writer or hosted main changed during landing verification".into());
    }
    Ok(
        json!({"status":"stopped", "run_id":run["run_id"], "session_id":session,
              "head":head, "landed":landed}),
    )
}

/// Confirm containment in this landing and wait for the owner to reach a stop boundary.
fn stop(record: &Path, landed: &str) -> Result<Value, String> {
    let mut receipt = {
        let _guard = lock(record)?.ok_or("writer has an active worktree operation")?;
        let path = marker(record)?;
        let saved = path.is_file().then(|| read(&path)).transpose()?;
        match saved {
            Some(saved) if saved["status"] == "stopped" && saved["landed"] == landed => saved,
            _ => {
                let receipt = proof(record, &read(record)?, landed)?;
                atomic_write_private(&path, receipt.to_string().as_bytes())
                    .map_err(|_| "cannot preserve writer stop receipt")?;
                receipt
            }
        }
    };
    let quiescent = supervisor_lock(record)?;
    if quiescent.is_none() || surviving_writer_processes(&read(record)?) {
        receipt["status"] = json!("stopping");
    }
    Ok(receipt)
}

pub(crate) fn stop_cli(args: Vec<String>) -> Result<(), String> {
    let [head, paths @ ..] = args.as_slice() else {
        return Err("usage: pg-spawnd writer-stop MERGED_SHA RECORD...".into());
    };
    if !sha(head) || paths.is_empty() {
        return Err("writer-stop requires a full merged SHA and at least one record".into());
    }
    let rows: Vec<_> = paths
        .iter()
        .map(|path| {
            stop(Path::new(path), head)
                .unwrap_or_else(|reason| json!({"status":"kept", "record":path, "reason":reason}))
        })
        .collect();
    println!("{}", json!(rows));
    Ok(())
}

/// Retire the cooperative stop only after its supervisor has reached a terminal boundary.
pub(crate) fn take_resume(record: &Path) -> Result<Value, String> {
    let _guard = lock(record)?.ok_or("writer still has an active worktree operation")?;
    let run = read(record)?;
    if surviving_writer_processes(&run) {
        return Err("writer supervisor has not finished stopping".into());
    }
    let path = marker(record)?;
    if run["landing_resume"] == true && !path.exists() {
        return Ok(run);
    }
    if !matches!(
        run["status"].as_str(),
        Some("stopped" | "completed" | "failed")
    ) {
        return Err("writer supervisor has not finished stopping".into());
    }
    let receipt = read(&path)?;
    if receipt["status"] != "stopped"
        || receipt["session_id"] != run["session_id"]
        || receipt["run_id"] != run["run_id"]
    {
        return Err("stored session differs from the stopped writer".into());
    }
    let mut resumed = run;
    resumed["landing_resume"] = json!(true);
    // Persist the resume request before releasing the old stop marker so a
    // caller can replay it if the owner dies at this boundary.
    atomic_write_private(record, resumed.to_string().as_bytes())
        .map_err(|_| "cannot persist writer resume")?;
    fs::remove_file(path).map_err(|_| "cannot release writer stop")?;
    Ok(resumed)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A terminal record with a surviving process keeps its landing receipt pending.
    #[test]
    fn writer_stop_keeps_a_recorded_survivor_pending() {
        let directory = tempfile::tempdir().unwrap();
        let record = directory.path().join("record.json");
        let landed = "a".repeat(40);
        let receipt = json!({"status":"stopped","landed":landed});
        fs::write(&record, json!({"survivors":[42]}).to_string()).unwrap();
        fs::write(marker(&record).unwrap(), receipt.to_string()).unwrap();
        assert_eq!(stop(&record, &landed).unwrap()["status"], "stopping");
        fs::write(&record, "{}").unwrap();
        assert_eq!(stop(&record, &landed).unwrap(), receipt);
    }

    /// A stop receipt issued for one merge cannot release cleanup for another merge.
    #[test]
    fn writer_stop_revalidates_a_receipt_from_another_landing() {
        let directory = tempfile::tempdir().unwrap();
        let record = directory.path().join("record.json");
        let first = "a".repeat(40);
        let next = "b".repeat(40);
        let existing = json!({
            "status": "stopped", "run_id": "run-fixture", "session_id": "fixture-session",
            "head": "c".repeat(40), "landed": first,
        });
        fs::write(
            &record,
            json!({"run_id":"run-fixture","run_kind":"native-codex"}).to_string(),
        )
        .unwrap();
        let path = marker(&record).unwrap();
        fs::write(&path, existing.to_string()).unwrap();
        assert_eq!(stop(&record, &first).unwrap(), existing);
        assert_eq!(
            stop(&record, &next).unwrap_err(),
            "writer has no resumable session"
        );
        assert_eq!(read(&path).unwrap(), existing);
    }

    #[test]
    fn launch_replay_cannot_overwrite_pending_recovery() {
        let state = tempfile::tempdir().unwrap();
        let run = state.path().join("runs/run-pending");
        fs::create_dir_all(&run).unwrap();
        let path = run.join("record.json");
        let failed = json!({
            "run_id": "run-pending", "run_kind": "native-codex", "status": "failed",
            "reason": "uncommitted_edits", "recovery": {"patch": "fixture.patch"}
        });
        fs::write(&path, failed.to_string()).unwrap();
        let replay =
            json!({"run_id": "run-pending", "run_kind": "native-codex", "status": "running"});
        let error = claim_launch(&path, &replay).unwrap_err();
        assert!(error.contains("pending uncommitted edits"));
        assert_eq!(read(&path).unwrap(), failed);
    }

    #[test]
    fn cooperative_stop_reports_stopping_until_the_supervisor_releases_the_run() {
        let temp = tempfile::tempdir().unwrap();
        let record = temp.path().join("record.json");
        let landed = "a".repeat(40);
        fs::write(&record, "{}").unwrap();
        fs::write(
            marker(&record).unwrap(),
            json!({"status":"stopped", "landed":landed}).to_string(),
        )
        .unwrap();
        let active = supervisor_guard(&record).unwrap();
        assert_eq!(stop(&record, &landed).unwrap()["status"], "stopping");
        drop(active);
        assert_eq!(stop(&record, &landed).unwrap()["status"], "stopped");
    }

    #[test]
    fn pipeline_lock_applies_across_runs_for_the_same_worktree() {
        let temp = tempfile::tempdir().unwrap();
        let cwd = temp.path().join("clone");
        let other = temp.path().join("other-clone");
        fs::create_dir(&cwd).unwrap();
        fs::create_dir(&other).unwrap();
        let record = |id: &str, cwd: &Path| {
            let run = temp.path().join("runs").join(id);
            fs::create_dir_all(&run).unwrap();
            let path = run.join("record.json");
            fs::write(
                &path,
                json!({"run_id": id, "run_kind": "native-codex", "cwd": cwd}).to_string(),
            )
            .unwrap();
            path
        };
        let first = record("run-first", &cwd);
        let duplicate = record("run-second", &cwd);
        let independent = record("run-third", &other);
        let held = supervisor_guard(&first).unwrap();
        assert!(supervisor_guard(&duplicate)
            .unwrap_err()
            .contains("writer_clone_busy"));
        let _independent = supervisor_guard(&independent).unwrap();
        drop(held);
        supervisor_guard(&duplicate).unwrap();
    }

    #[test]
    fn resume_reuses_the_preserved_session_after_an_interrupted_handoff() {
        let tmp = tempfile::tempdir().unwrap();
        let record = tmp.path().join("record.json");
        let marker = marker(&record).unwrap();
        let row =
            json!({"run_id":"run-fixture", "session_id":"fixture-session", "status":"stopped"});
        fs::write(&record, row.to_string()).unwrap();
        fs::write(&marker, row.to_string()).unwrap();
        let _supervisor = supervisor_guard(&record).unwrap();
        assert!(supervisor_guard(&record).is_err());
        assert!(mutation_guard(&record).is_err());
        let resume = take_resume(&record).unwrap();
        assert_eq!(resume["session_id"], "fixture-session");
        assert!(!marker.exists());
        assert_eq!(take_resume(&record).unwrap(), resume);
    }
}
