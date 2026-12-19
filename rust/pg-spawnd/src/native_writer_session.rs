//! Codex turn transport and private follow-up briefs on the writer host.
use super::preflight::preflight;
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

/// Check the assigned scope in the original brief before publishing a fix-turn receipt.
fn follow_up_has_scope(brief: &str) -> bool {
    let (mut batch, mut review_only) = (false, false);
    let unquoted: Vec<_> = pg_worker_core::review_split::unquoted_lines(brief).collect();
    let mut lines = unquoted.iter().copied().map(str::trim_end);
    let item_heading = lines.by_ref().find_map(|line| {
        batch |= matches!(line, "# Batch writer" | "# Batch writer brief");
        review_only |= line == "Scope: review-only";
        let (marker, title) = line.split_once(' ')?;
        (matches!(marker, "#" | "##") && matches!(title, "Items" | "Item map" | "Work items"))
            .then_some(marker)
    });
    if review_only {
        return true;
    }
    if let Some(marker) = item_heading {
        let assignment = lines
            .take_while(|line| {
                !(line.starts_with("# ") || marker == "##" && line.starts_with("## "))
            })
            .collect::<Vec<_>>()
            .join("\n");
        return !super::context::item_keys(&assignment).is_empty();
    }
    if batch || pg_spawnd::role_header::skill_name(brief) == "batch-writer" {
        return !super::context::item_keys(&unquoted.join("\n")).is_empty();
    }
    !brief.trim().is_empty()
}

pub(super) const LANGUAGE_BASE_ENV: &str = "PG_WRITER_LANGUAGE_BASE";
pub(super) const LANGUAGE_REFUSAL_ENV: &str = "PG_WRITER_LANGUAGE_REFUSAL";

/// Put the hook's record in the turn's writable directory, including under the lab jail.
fn language_refusal_path(host: &Host, directory: &Path) -> std::path::PathBuf {
    let path = if host.lab.enabled {
        "lab-tmp/language-refusal.json"
    } else {
        "language-refusal.json"
    };
    directory.join(path)
}

/// Supply the pinned base and the owned refusal record after filtering inherited variables.
pub(super) fn language_env(host: &Host, command: &mut Command, directory: &Path) {
    command
        .env(LANGUAGE_BASE_ENV, host.base_pin())
        .env(LANGUAGE_REFUSAL_ENV, language_refusal_path(host, directory));
}

/// Retrieve the refusal left by the commit hook during the completed turn.
pub(super) fn language_refusal(host: &Host) -> Result<Option<String>, String> {
    use pg_spawnd::record_file::{read_json, ReadError};
    let directory = host
        .record_path
        .parent()
        .ok_or("record directory missing")?;
    match read_json(&language_refusal_path(host, directory)) {
        Ok(Value::String(refusal)) if !refusal.is_empty() => Ok(Some(refusal)),
        Err(ReadError::Missing) => Ok(None),
        _ => Err("invalid writer language refusal record".into()),
    }
}

/// Send a new turn inline or publish the original brief and a resumed turn in a private file.
fn follow_up_payload(
    host: &Host,
    directory: &Path,
    session: Option<&str>,
    prompt: &str,
) -> Result<String, String> {
    let turn = format!(
        "{prompt}\nReview directory: {}\nOutput directory: {}\n",
        host.reviews.display(),
        host.output_directory().display()
    );
    if session.is_none() {
        return Ok(turn);
    }
    if !follow_up_has_scope(&host.brief) {
        return Err("follow-up brief: original work-item section is empty".into());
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

/// Run a turn under the live host disk stop floor.
pub(super) fn execute(host: &Host, session: Option<&str>, prompt: &str) -> Result<String, String> {
    execute_with_disk_guard(
        host,
        session,
        prompt,
        || host.confirm_disk_floor(2, || host.free()),
        preflight,
    )
}

/// Preflight a turn before launching it and check the disk floor while the child runs.
pub(super) fn execute_with_disk_guard(
    host: &Host,
    session: Option<&str>,
    prompt: &str,
    disk_guard: impl Fn() -> Result<(), String>,
    probe: impl FnOnce(&Host, &Path, &Command) -> Result<(), String>,
) -> Result<String, String> {
    let _guard = crate::writer_control::mutation_guard(&host.record_path)?;
    // The caller PATH recorded at admission selects Codex for every launch and resume.
    let codex = crate::native_writer_tool::resolve(host.tool_path.as_ref(), &host.cwd)?;
    let directory = host
        .record_path
        .parent()
        .ok_or("record directory missing")?;
    match fs::remove_file(language_refusal_path(host, directory)) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("clear writer language refusal: {error}")),
    }
    let log_path = directory.join("native.log");
    let log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|e| e.to_string())?;
    let log_start = log.metadata().map_err(|e| e.to_string())?.len();
    let mut command = host.writer_command(&codex, session, directory)?;
    let pin = host.cargo_build()?;
    probe(host, &codex, &command)?;
    command
        .stdout(log.try_clone().map_err(|e| e.to_string())?)
        .stderr(log);
    let payload = follow_up_payload(host, directory, session, prompt)?;
    let mut input = tempfile::tempfile_in(directory).map_err(|e| e.to_string())?;
    input
        .write_all(payload.as_bytes())
        .map_err(|e| e.to_string())?;
    input.rewind().map_err(|e| e.to_string())?;
    pg_worker_core::host_command::child_stdin(&mut command, Some(Stdio::from(input)));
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
    #[cfg(target_os = "linux")]
    let group = {
        use pg_worker_core::run::{group::Identity, group_unix};
        let roots = group_unix::Roots::default();
        let pid = child.id();
        group_unix::UnixGroup {
            identity: Identity {
                pid,
                start_time: group_unix::proc_start_time(&roots.proc, pid),
                group: None,
            },
            roots,
        }
    };
    let waiting = (|| loop {
        if turn_exited(&mut child)? {
            return Ok::<_, String>(());
        }
        disk_guard()?;
        std::thread::sleep(Duration::from_secs(1));
    })();
    #[cfg(target_os = "linux")]
    {
        use pg_worker_core::run::group::{stop_group, StopOutcome};
        // Background tools can still write the turn log after Codex returns.
        match stop_group(&group, Duration::ZERO, Duration::from_secs(5)) {
            StopOutcome::Empty => {}
            StopOutcome::Survivors(pids) => {
                return Err(format!("kill_incomplete: native turn survivors {pids:?}"));
            }
        }
    }
    let result = (|| {
        #[cfg(target_os = "linux")]
        let status = child.wait().map_err(|e| e.to_string());
        waiting?;
        #[cfg(not(target_os = "linux"))]
        let status = child.wait().map_err(|e| e.to_string());
        let status = status?;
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
    #[cfg(not(target_os = "linux"))]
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

/// Keep the Linux leader reserved until its process group has been stopped.
fn turn_exited(child: &mut std::process::Child) -> Result<bool, String> {
    #[cfg(target_os = "linux")]
    {
        pg_worker_core::run::group_unix::leader_exited(child)
            .map_err(|error| format!("observe native turn leader: {error}"))
    }
    #[cfg(not(target_os = "linux"))]
    child
        .try_wait()
        .map(|status| status.is_some())
        .map_err(|error| error.to_string())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn batch_fix_writer_preflight_also_fences_legacy_and_resumed_turns() {
        for session in [None, Some("fixture")] {
            let dir = tempfile::tempdir().unwrap();
            let (mut host, _, _) = fixture_host(&dir);
            let run = host.record_path.parent().unwrap();
            fs::create_dir(run).unwrap();
            fs::write(
                &host.record_path,
                json!({"cargo_build": pg_worker_core::cargo_build_target::Placement::legacy(dir.path().join("target"))})
                    .to_string(),
            ).unwrap();
            pg_worker_core::executable_test_support::write_private_executable(
                dir.path().join("codex"),
                "#!/bin/sh\necho launched\nexit 17\n",
            );
            host.tool_path = std::env::join_paths(
                std::iter::once(dir.path().to_path_buf())
                    .chain(std::env::split_paths(&host.tool_path)),
            )
            .unwrap()
            .into_string()
            .unwrap();
            let error = execute_with_disk_guard(
                &host,
                session,
                "fixture",
                || Ok(()),
                |_, _, _| Err("preflight_approval: fixture".into()),
            )
            .unwrap_err();
            assert_eq!(error, "preflight_approval: fixture");
            assert!(!fs::read_to_string(run.join("native.log"))
                .unwrap()
                .contains("launched"));
        }
    }
    use crate::native_writer_host::sandbox_tests::fixture_host;
    use serde_json::json;
    use std::process::Command;
    /// A fix launch retains the admitted item map and rejects an explicitly empty one.
    #[test]
    fn follow_up_preserves_the_original_item_scope() {
        let dir = tempfile::tempdir().unwrap();
        let (mut host, _, _) = fixture_host(&dir);
        host.brief =
            "# Batch writer brief\r\n# Items\r\n\r\n# Run values\r\nNAME: fixture\r\n".into();
        assert!(follow_up_payload(&host, dir.path(), Some("session"), "fix").is_err());
        host.brief = "## Work items\n\n## Notes\n### p:UNASSIGNED\n".into();
        assert!(follow_up_payload(&host, dir.path(), Some("session"), "fix").is_err());

        for brief in [
            "# Batch writer brief\r\n# Items\r\n### p:CLAIMED | Assigned work\r\nWhy: keep this exact text.  \r\n# Run values\r\nNAME: fixture\r\n",
            "# Batch writer brief\nScope: review-only\n# Items\n\n# Run values\nNAME: fixture\n",
            "## Work items\n### p:CLAIMED\n\n## Notes\n",
        ] {
            host.brief = brief.into();
            let payload = follow_up_payload(&host, dir.path(), Some("session"), "fix").unwrap();
            let path: std::path::PathBuf = serde_json::from_str(
                payload.strip_prefix("Read follow-up brief at ").unwrap().trim_end(),
            ).unwrap();
            let saved = fs::read_to_string(path).unwrap();
            assert_eq!(
                saved.split_once("\n\n# Follow-up\n\n").unwrap().0,
                brief,
                "the receipt retains the whole original brief, including line endings"
            );
        }
    }

    /// A fix turn retains the dispatched item text and refuses an empty assignment.
    #[test]
    fn fix_launch_requires_original_work_items_or_review_only_scope() {
        let dir = tempfile::tempdir().unwrap();
        let (mut host, _, _) = fixture_host(&dir);
        fs::create_dir(&host.reviews).unwrap();
        let receipts = &host.reviews;
        for missing in [
            "",
            "# Batch writer brief\n\n# Run values\nNAME: fixture\n```md\n### demo:UNASSIGNED\n```",
            "# Run values\nNAME: fixture\n\n# Items\n\n# Notes\n### demo:UNASSIGNED",
            "# Item map\n\n```md\n### demo:UNASSIGNED\n```\n\n# Follow-up notes\nScope: review-only",
        ] {
            host.brief = missing.into();
            let error = follow_up_payload(&host, receipts, Some("fixture"), "fix").unwrap_err();
            assert_eq!(
                error,
                "follow-up brief: original work-item section is empty"
            );
        }
        assert_eq!(fs::read_dir(receipts).unwrap().count(), 0);

        for original in [
            "# Run values\nNAME: fixture\n\n# Items\n\n### demo:CLAIMED\nWhy: original text  \n",
            "# Item map\n\nPlan item: demo:CLAIMED\n\nWhy: original text",
            "# Run values\nScope: review-only\n\n# Items\n",
            "Implement the described change in the fixture repository.",
        ] {
            host.brief = original.into();
            let pointer = follow_up_payload(&host, receipts, Some("fixture"), "fix").unwrap();
            let path: String =
                serde_json::from_str(pointer.strip_prefix("Read follow-up brief at ").unwrap())
                    .unwrap();
            let receipt = fs::read_to_string(path).unwrap();
            assert_eq!(
                receipt,
                format!(
                    "{original}\n\n# Follow-up\n\nfix\nReview directory: {}\nOutput directory: {}\n",
                    host.reviews.display(),
                    host.output_directory().display()
                )
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn successful_native_turn_reaps_its_background_test_process() {
        use pg_worker_core::run::group_unix::parse_stat;

        let dir = tempfile::tempdir().unwrap();
        let (mut host, _, cwd) = fixture_host(&dir);
        fs::create_dir(host.record_path.parent().unwrap()).unwrap();
        pg_worker_core::executable_test_support::write_private_executable(
            dir.path().join("codex"),
            r#"#!/bin/sh
sleep 600 </dev/null >/dev/null 2>&1 &
echo "$!" > background.pid
printf '%s\n' '{"type":"thread.started","thread_id":"fixture"}' '{"type":"turn.completed"}'
"#,
        );
        host.tool_path = std::env::join_paths(
            std::iter::once(dir.path().to_path_buf()).chain(std::env::split_paths(&host.tool_path)),
        )
        .unwrap()
        .into_string()
        .unwrap();
        let result = execute_with_disk_guard(&host, None, "fixture", || Ok(()), |_, _, _| Ok(()));
        let pid: i32 = fs::read_to_string(cwd.join("background.pid"))
            .unwrap_or_else(|error| panic!("fixture did not start: {result:?}: {error}"))
            .trim()
            .parse()
            .unwrap();
        let live = fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|stat| parse_stat(&stat))
            .is_some_and(|(state, _, _)| !matches!(state, 'Z' | 'X'));
        if live {
            // SAFETY: the fixture started this process and it has a 600-second lifetime.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
        assert_eq!(result.as_deref(), Ok("fixture"));
        assert!(!live, "the writer left its test process running");
    }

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
                "#!/bin/sh\necho launched\n[ -d \"$CARGO_TARGET_DIR\" ] || exit 9\ncat > writer-input.txt\nprintf '%s\\n' '{\"type\":\"thread.started\",\"thread_id\":\"fixture\"}' '{\"type\":\"turn.completed\"}'\n",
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
            let result = execute_with_disk_guard(
                &host,
                None,
                "fixture",
                || host.free()?.require(2),
                |_, _, _| Ok(()),
            );
            if blocked {
                let error = result.unwrap_err();
                assert_eq!(error.lines().count(), 1, "{error}");
                assert!(!fs::read_to_string(run.join("native.log"))
                    .unwrap()
                    .contains("launched"));
            } else {
                assert_eq!(result.as_deref(), Ok("fixture"), "{result:?}");
                assert!(fs::read_to_string(host.cwd.join("writer-input.txt"))
                    .unwrap()
                    .starts_with("fixture\n"));
            }
        }
    }
}
