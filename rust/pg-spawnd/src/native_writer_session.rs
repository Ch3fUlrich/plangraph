//! Codex turn transport and private follow-up briefs on the writer host.
use super::Host;
use pg_worker_core::host_readiness::{bwrap_start_failure, sandbox_unavailable};
use serde_json::Value;
use std::{
    fs,
    io::{BufRead, BufReader, Seek, SeekFrom, Write},
    path::Path,
    process::{Command, Stdio},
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
    let mut command = host.writer_command(&codex, session, directory)?;
    let pin = host.cargo_build()?;
    if session.is_none()
        && super::commands::read_record(&host.record_path)
            .is_ok_and(|record| record["resolved_tools"]["codex"].is_string())
    {
        preflight(host, &codex, &command)?;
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
        #[cfg(target_os = "linux")]
        {
            let supervisor = std::process::id();
            // SAFETY: the child calls only kernel operations before exec.
            unsafe {
                command.pre_exec(move || {
                    if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    if libc::getppid() as u32 != supervisor {
                        return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
                    }
                    Ok(())
                });
            }
        }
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
    result
}

/// Test the resolved Codex executable and its sandbox in the actual writer checkout.
fn preflight(host: &Host, codex: &Path, writer: &Command) -> Result<(), String> {
    let setting = |name: &str| {
        writer
            .get_envs()
            .find(|(key, _)| *key == name)
            .map_or_else(
                || std::env::var_os(name),
                |(_, value)| value.map(ToOwned::to_owned),
            )
            .filter(|value| !value.is_empty())
    };
    let codex_home = setting("CODEX_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            setting("HOME")
                .or_else(|| setting("USERPROFILE"))
                .map(|home| std::path::PathBuf::from(home).join(".codex"))
        })
        .ok_or("preflight_approval: Codex settings home is unavailable")?;
    if !pg_worker_core::host_readiness::unattended_codex_approval(&codex_home) {
        return Err(
            "preflight_approval: the unattended writer requires approval_policy=never".into(),
        );
    }
    let mut command = pg_worker_core::writer_families::python_command(host.python_src.as_deref());
    command
        .current_dir(&host.cwd)
        .env("PATH", &host.tool_path)
        .args(["-c", "import sys; from plangraph.spawner.launch_spec import native_codex_preflight; sys.exit(native_codex_preflight(sys.argv[1:]))"])
        .arg(codex)
        .arg(&host.state);
    for option in writer
        .get_args()
        .filter(|arg| arg.to_string_lossy().starts_with("sandbox_"))
    {
        command.arg("-c").arg(option);
    }
    let output = pg_worker_core::host_command::capture(&mut command, Duration::from_secs(1500))
        .map_err(|error| format!("preflight_shell: {error}"))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(stderr
        .lines()
        .find(|line| line.starts_with("preflight_"))
        .unwrap_or("preflight_shell: native preflight process failed")
        .to_owned())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::native_writer_host::sandbox_tests::fixture_host;
    use serde_json::json;

    #[test]
    fn native_preflight_rejects_interactive_approval_before_launching() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _, _) = fixture_host(&dir);
        fs::write(
            dir.path().join("config.toml"),
            "approval_policy = \"on-request\"\n",
        )
        .unwrap();
        let mut writer = Command::new("fixture-no-model");
        writer.env("CODEX_HOME", dir.path());
        let refusal = preflight(&host, Path::new("fixture-no-model"), &writer).unwrap_err();
        assert!(refusal.starts_with("preflight_approval:"), "{refusal}");
    }

    /// The sandbox process sees an existing leased target, or the turn stops before launching.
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
            } else {
                fs::create_dir(&parent).unwrap();
            }
            fs::write(
                &host.record_path,
                json!({"cargo_build": Placement::legacy(target.clone())}).to_string(),
            )
            .unwrap();
            pg_worker_core::executable_test_support::write_executable(
                dir.path().join("codex"),
                "#!/bin/sh\necho launched\n[ -d \"$CARGO_TARGET_DIR\" ] || exit 9\nprintf '%s\\n' '{\"type\":\"thread.started\",\"thread_id\":\"fixture\"}' '{\"type\":\"turn.completed\"}'\n",
            );
            pg_worker_core::executable_test_support::write_executable(
                dir.path().join("df"),
                "#!/bin/sh\necho 'fixture 10485760 0 10485760 0% /'\n",
            );
            host.tool_path = std::env::join_paths(
                std::iter::once(dir.path().to_path_buf())
                    .chain(std::env::split_paths(&host.tool_path)),
            )
            .unwrap()
            .into_string()
            .unwrap();
            let result = execute(&host, None, "fixture");
            if blocked {
                let error = result.unwrap_err();
                assert_eq!(error.lines().count(), 1, "{error}");
                assert!(!fs::read_to_string(run.join("native.log"))
                    .unwrap()
                    .contains("launched"));
            } else {
                assert_eq!(result.as_deref(), Ok("fixture"), "{result:?}");
            }
        }
    }
}
