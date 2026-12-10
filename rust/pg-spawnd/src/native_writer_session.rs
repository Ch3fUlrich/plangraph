//! Codex turn transport and private follow-up briefs on the writer host.
use super::Host;
use pg_worker_core::host_readiness::{
    bwrap_start_failure, sandbox_unavailable, SANDBOX_UNAVAILABLE,
};
use serde_json::Value;
use std::{
    fs,
    io::{BufRead, BufReader, Seek, SeekFrom, Write},
    path::Path,
    process::Stdio,
    time::Duration,
};

fn follow_up_payload(
    host: &Host,
    directory: &Path,
    session: Option<&str>,
    prompt: &str,
) -> Result<String, String> {
    let turn = format!("{prompt}\nReview directory: {}\n", host.reviews.display());
    if session.is_none() {
        return Ok(turn);
    }
    let mut file = tempfile::Builder::new()
        .prefix("follow-up-")
        .suffix(".md")
        .tempfile_in(directory)
        .map_err(|e| format!("follow-up brief: {e}"))?;
    write!(file, "{}\n\n# Follow-up\n\n{turn}", host.brief)
        .and_then(|()| file.as_file().sync_all())
        .map_err(|e| format!("follow-up brief: {e}"))?;
    let path = file
        .into_temp_path()
        .keep()
        .map_err(|e| format!("follow-up brief: {e}"))?;
    let path = serde_json::to_string(&path).map_err(|e| format!("follow-up brief path: {e}"))?;
    Ok(format!("Read follow-up brief at {path}\n"))
}

pub(super) fn execute(host: &Host, session: Option<&str>, prompt: &str) -> Result<String, String> {
    let _guard = crate::writer_control::mutation_guard(&host.record_path)?;
    // The caller PATH recorded at admission selects Codex for every launch and resume.
    let codex = crate::native_writer_tool::resolve(host.tool_path.as_ref(), &host.cwd)?;
    let directory = host
        .record_path
        .parent()
        .ok_or("record directory missing")?;
    let log_path = directory.join("native.log");
    let log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|e| e.to_string())?;
    let log_start = log.metadata().map_err(|e| e.to_string())?.len();
    let mut command = host.writer_command(codex, session, directory)?;
    let configured = command
        .get_envs()
        .find_map(|(key, value)| (key == "CARGO_TARGET_DIR").then_some(value).flatten());
    let pin = host.cargo_build()?;
    let target_error = |error: std::io::Error| {
        format!(
            "{SANDBOX_UNAVAILABLE} cannot prepare CARGO_TARGET_DIR {:?}: {error}",
            pin.primary
        )
    };
    let target =
        pg_worker_core::cargo_cache::require_writer_target(&host.cwd, configured, &pin.primary)
            .map_err(target_error)?;
    command
        .env("CARGO_TARGET_DIR", &target)
        .env("CARGO_BUILD_BUILD_DIR", &target);
    #[cfg(target_os = "linux")]
    let (_mount, cargo_lease) = pg_worker_core::cargo_cache::build_writer_lease(&pin, &target)
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::WouldBlock {
                error.to_string()
            } else {
                target_error(error)
            }
        })?;
    // A mounted lease creates its target through the pinned mount. For a legacy
    // target, keep the lease held while creating the path Codex will mount.
    if !cfg!(target_os = "linux") || pin.mount.is_none() {
        fs::create_dir_all(&target).map_err(target_error)?;
    }
    command
        .stdout(log.try_clone().map_err(|e| e.to_string())?)
        .stderr(log);
    let payload = follow_up_payload(host, directory, session, prompt)?;
    let mut input = tempfile::tempfile_in(directory).map_err(|e| e.to_string())?;
    input
        .write_all(payload.as_bytes())
        .map_err(|e| e.to_string())?;
    input.rewind().map_err(|e| e.to_string())?;
    command.stdin(Stdio::from(input));
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    pin.revalidate().map_err(|e| e.to_string())?;
    let mut child = command.spawn().map_err(|e| e.to_string())?;
    let result = (|| {
        let status = loop {
            if host.free()? < 2 {
                return Err("disk_low: under 2 GB stop floor".into());
            }
            if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
                break status;
            }
            std::thread::sleep(Duration::from_secs(1));
        };
        let mut log = fs::File::open(&log_path).map_err(|e| e.to_string())?;
        log.seek(SeekFrom::Start(log_start))
            .map_err(|e| e.to_string())?;
        let mut completed = false;
        let mut working_shell = false;
        let mut sandbox_error = None;
        let mut quota = None;
        let mut thread_id = session.map(str::to_owned);
        for line in BufReader::new(log).lines() {
            let line = line.map_err(|e| e.to_string())?;
            quota = quota.or_else(|| crate::native_writer::quota::from_log_line(&line));
            let Ok(event) = serde_json::from_str::<Value>(&line) else {
                if let Some(error) = bwrap_start_failure(&line) {
                    sandbox_error = Some(sandbox_unavailable(error));
                }
                continue;
            };
            let item = &event["item"];
            if event["type"] == "item.completed" && item["type"] == "command_execution" {
                if item["exit_code"].as_i64() == Some(0) {
                    working_shell = true;
                } else if let Some(error) = item["aggregated_output"]
                    .as_str()
                    .and_then(bwrap_start_failure)
                {
                    sandbox_error = Some(sandbox_unavailable(error));
                }
            }
            if event["type"] == "turn.completed" {
                completed = true;
            }
            if event["type"] == "thread.started" {
                thread_id = event["thread_id"].as_str().map(str::to_owned);
            }
        }
        if let Some(error) = sandbox_error.filter(|_| !working_shell) {
            return Err(error);
        }
        // A usage limit ends the turn with an error; a turn that completed is not one.
        if let Some(limit) = quota.filter(|_| !completed) {
            return Err(limit.error());
        }
        if !status.success() {
            return Err(format!("codex failed: {status}"));
        }
        if !completed {
            return Err("codex ended without a result line".into());
        }
        let actual = thread_id.ok_or("codex did not report a session id")?;
        if session.is_some_and(|expected| expected != actual) {
            return Err("codex reported a different session during resume".into());
        }
        Ok(actual)
    })();
    if result.is_err() {
        #[cfg(unix)]
        unsafe {
            libc::killpg(child.id() as i32, libc::SIGKILL);
        }
        let _ = child.kill();
        let _ = child.wait();
    }
    #[cfg(target_os = "linux")]
    drop(cargo_lease);
    #[cfg(target_os = "linux")]
    if let Ok(mut log) = fs::OpenOptions::new().append(true).open(&log_path) {
        let trim = pg_worker_core::disk_runtime::post_run_cargo(&host.cwd, &pin)
            .and_then(|report| serde_json::to_string(&report).map_err(std::io::Error::other));
        match trim {
            Ok(report) => {
                let _ = writeln!(log, "cargo post-run trim: {report}");
            }
            Err(error) => {
                let _ = writeln!(log, "cargo post-run trim skipped: {error}");
            }
        }
    }
    result
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::native_writer_host::sandbox_tests::fixture_host;
    use serde_json::json;

    /// The sandbox process sees an existing target, or the turn stops before launching.
    #[test]
    fn native_turn_creates_cargo_target_before_starting_codex() {
        use pg_worker_core::cargo_build_target::Placement;

        for blocked in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (mut host, _, _) = fixture_host(&dir);
            let run = host.record_path.parent().unwrap();
            fs::create_dir(run).unwrap();
            let parent = dir.path().join("admitted");
            let target = parent.join("target");
            if blocked {
                fs::write(&parent, "").unwrap();
            }
            fs::write(
                &host.record_path,
                json!({"cargo_build": Placement::legacy(target.clone())}).to_string(),
            )
            .unwrap();
            pg_worker_core::executable_test_support::write_executable(
                &dir.path().join("codex"),
                "#!/bin/sh\necho launched\n[ -d \"$CARGO_TARGET_DIR\" ] || exit 9\nprintf '%s\\n' '{\"type\":\"thread.started\",\"thread_id\":\"fixture\"}' '{\"type\":\"turn.completed\"}'\n",
            );
            pg_worker_core::executable_test_support::write_executable(
                &dir.path().join("df"),
                "#!/bin/sh\necho 'fixture 10485760 0 10485760 0% /'\n",
            );
            host.tool_path = std::env::join_paths(
                std::iter::once(dir.path().to_path_buf())
                    .chain(std::env::split_paths(host.tool_path.as_ref())),
            )
            .unwrap()
            .into_string()
            .unwrap();
            assert!(!target.exists());
            let result = execute(&host, None, "fixture");
            if blocked {
                let error = result.unwrap_err();
                assert_eq!(error.lines().count(), 1, "{error}");
                assert!(
                    error.starts_with(pg_worker_core::host_readiness::SANDBOX_UNAVAILABLE),
                    "{error}"
                );
                assert!(
                    error.contains("CARGO_TARGET_DIR")
                        && error.contains(&*target.to_string_lossy()),
                    "{error}"
                );
                assert!(!fs::read_to_string(run.join("native.log"))
                    .unwrap()
                    .contains("launched"));
            } else {
                assert_eq!(result.as_deref(), Ok("fixture"), "{result:?}");
                assert!(target.is_dir());
            }
        }
    }
}
