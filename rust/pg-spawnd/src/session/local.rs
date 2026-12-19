//! Admission and dispatch on the Claude session's execution host.

use super::paths::{io_text, normalize, read_text, resolve, shell_quote, var, Paths};
use super::{
    cargo_env, external_run, identity,
    placement::Host,
    policy::Admission,
    process, remote,
    request::{Request, ResumeIdentity},
    resume_contract, role_of, settings, storage,
};
use serde_json::json;
use std::{
    borrow::Cow,
    io::{self, Write},
    path::Path,
    process::Command,
};

/// Admit and launch a Claude session on this host.
pub(super) fn local(
    request: &Request,
    paths: &Paths,
    admission: &Admission,
    host: &Host,
    resume: Option<&ResumeIdentity>,
    out: &mut dyn Write,
) -> io::Result<i32> {
    let args = &request.args;
    let message = admission.message(request.legacy_respawn);
    let admission_suffix = if message.is_empty() {
        String::new()
    } else {
        format!(": {message}")
    };
    if !args.dry {
        if let Some(error) = admission.caps.error {
            eprintln!("fleet-launch: warning: {error}");
        }
        if !message.is_empty() {
            eprintln!("fleet-launch: admission{admission_suffix}");
        }
    }
    let log = |outcome, name| {
        if args.dry {
            return true;
        }
        storage::record_outcome(admission, outcome, name)
    };
    if !admission.allowed {
        if args.dry {
            eprintln!("fleet-launch: admission refused{admission_suffix}");
        }
        log("refused", None);
        return Ok(2);
    }
    if !Path::new(&args.cwd).is_dir() {
        log("refused", None);
        eprintln!("fleet-launch: cwd {} is not a directory", args.cwd);
        return Ok(2);
    }
    let spawner_state = match external_run::spawner_state() {
        Ok(state) => Some(state),
        Err(_) if args.dry && !args.respawn => None,
        Err(error) => {
            log("refused", None);
            eprintln!("fleet-launch: {error}");
            return Ok(2);
        }
    };
    let mut admitted = if args.respawn {
        match external_run::restart_admitted(
            spawner_state.as_ref().expect("respawn state"),
            &request.spec,
        ) {
            Ok(admitted) => admitted,
            Err(error) => {
                log("refused", None);
                eprintln!("fleet-launch: original fleet run: {error}");
                return Ok(2);
            }
        }
    } else {
        json!({})
    };
    if let Some(cwd) = admitted["cwd"].as_str() {
        if resolve(Path::new(&args.cwd)) != Path::new(cwd) {
            log("refused", None);
            eprintln!("fleet-launch: respawn checkout differs from the admitted checkout");
            return Ok(2);
        }
    }
    let prompt_path = Path::new(&args.prompt);
    let supplied = || {
        if args.respawn {
            return external_run::read_writer_prompt(prompt_path, &args.role, Path::new(&args.cwd));
        }
        external_run::fresh_prompt(
            prompt_path,
            Path::new(&args.cwd),
            &args.role,
            admission.fields["card"].as_str(),
            args.option("lane-override"),
        )
        .map(|(prompt, fields)| {
            admitted = fields;
            prompt
        })
    };
    let prompt = match request
        .restart
        .as_ref()
        .map_or_else(supplied, |restart| Ok(restart.prompt.clone()))
    {
        Ok(prompt) => prompt,
        Err(error) => {
            log("refused", None);
            let message = io_text(&error, prompt_path);
            if message.starts_with("lane_base:") {
                eprintln!("fleet-launch: {message}");
            } else {
                eprintln!("fleet-launch: prompt file: {message}");
            }
            return Ok(2);
        }
    };
    let mcp = args
        .option("mcp")
        .filter(|s| !s.is_empty())
        .map_or_else(|| paths.mcp(), Into::into);
    let mcp = resolve(&mcp);
    if !mcp.is_file() {
        log("refused", None);
        eprintln!("fleet-launch: mcp config {} not found", mcp.display());
        return Ok(2);
    }
    let style = read_text(&paths.ops.join("terse-style.txt")).unwrap_or_default();
    let style = style.trim_end_matches('\n');
    let routing_style;
    let style = if args.role == "routing" {
        routing_style = format!(
            "{style}\n\nInvoke the skill router-core at startup (skills/router-core/SKILL.md in the plangraph checkout). Follow its Batch mode procedure for multi-item router work."
        );
        &routing_style
    } else {
        style
    };
    let _lock = if resume.is_none()
        && !args.dry
        && var("FLEET_DEFER_RECORD").as_deref() != Some("1")
    {
        match storage::role_lock(&paths.state, &args.role) {
            Ok(file) => Some(file),
            Err(error) => {
                log("refused", None);
                eprintln!("fleet-launch: {error}; no launch (a {} session may be live or starting: check `claude agents --json`)", args.role);
                return Ok(2);
            }
        }
    } else {
        None
    };
    let seq = if let Some(resume) = resume {
        resume.seq
    } else if args.dry {
        0
    } else if let Some(given) = var("FLEET_SESSION_SEQ")
        .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|n| *n > 0)
    {
        given
    } else {
        storage::next_seq(&paths.state)?
    };
    let name = resume.map_or_else(
        || Cow::Owned(format!("{}-{seq:04}", args.role)),
        |resume| Cow::Borrowed(resume.name.as_str()),
    );
    let hard = admission.caps.caps.hard;
    let settings = match settings::prepare(paths, &args.role, admission.caps.caps, !args.dry) {
        Ok(settings) => settings,
        Err(error) => {
            log("failed", None);
            eprintln!("fleet-launch: launch settings for hard cap {hard}: {error}");
            return Ok(2);
        }
    };
    let compact = &settings.compact;
    let deny = if role_of(&name) == "routing" {
        "Artifact,SendFeedback,Workflow,ReportFindings"
    } else {
        "Artifact,SendFeedback,Workflow,ReportFindings,AskUserQuestion"
    };
    let mut argv = vec!["claude", "--bg"];
    if let Some(resume) = resume {
        argv.extend(["--resume", resume.id.as_str()]);
    }
    let mcp_arg = mcp.to_string_lossy();
    let settings_arg = settings.path.to_string_lossy();
    #[cfg(target_os = "linux")]
    let mcp_index = argv.len() + 2;
    argv.extend([
        "--strict-mcp-config",
        "--mcp-config",
        &mcp_arg,
        "--remote-control",
        &name,
        "-n",
        &name,
        "--model",
        &args.model,
        "--effort",
        &args.effort,
        "--permission-mode",
        resume_contract::PERMISSION_MODE,
        "--settings",
        &settings_arg,
        "--disallowed-tools",
        deny,
        "--append-system-prompt",
        style,
    ]);
    if prompt.starts_with('-') {
        argv.push("--");
    }
    argv.push(&prompt);
    if resume.is_some() {
        if let Err(reason) =
            resume_contract::check(&argv, &request.spec, &json!(admission.caps.caps))
        {
            log("refused", None);
            eprintln!("fleet-launch: {reason}");
            return Ok(2);
        }
    }
    if args.dry {
        if let Err(error) = spawner_state
            .as_ref()
            .map(|state| external_run::reserve(state, &admitted, args))
            .transpose()
        {
            eprintln!("fleet-launch: {error}");
            return Ok(2);
        }
        eprintln!("fleet-launch: admission allowed{admission_suffix}");
        if settings.generated {
            eprintln!("fleet-launch: dry run: {} is written by the real launch (lean profile + both compact variables = {compact})", settings.path.display());
        }
        let command = argv
            .iter()
            .map(|arg| {
                if *arg == style || *arg == prompt {
                    format!("<{} chars>", arg.chars().count())
                } else {
                    shell_quote(arg)
                }
            })
            .collect::<Vec<_>>()
            .join(" ");
        writeln!(
            out,
            "cd {} && CLAUDE_CODE_AUTO_COMPACT_WINDOW={compact} {command}",
            shell_quote(&args.cwd)
        )?;
        return Ok(0);
    }
    // Resolved before the durable "starting" row and the registration: a bad setting must fail the launch cleanly.
    let (mut target_env, pin) = match cargo_env::launch_env(&paths.home, &std::env::current_dir()?)
    {
        Ok(env) => env,
        Err(error) => {
            log("refused", None);
            eprintln!("fleet-launch: {error}");
            return Ok(2);
        }
    };
    match crate::uv_guard::project_environment(Path::new(&args.cwd), &paths.home) {
        Ok(Some(env)) => target_env.push((crate::uv_guard::PROJECT_ENV, env.into_os_string())),
        Ok(None) => {}
        Err(error) => {
            log("refused", None);
            eprintln!("fleet-launch: {error}");
            return Ok(2);
        }
    }
    let _lease = match cargo_env::lease(pin.as_ref()) {
        Ok(lease) => lease,
        Err(error) => {
            log("refused", None);
            eprintln!("fleet-launch: {error}");
            return Ok(2);
        }
    };
    let spawner_state = spawner_state.expect("live launch state");
    let reservation = match external_run::reserve(&spawner_state, &admitted, args) {
        Ok(reservation) => reservation,
        Err(error) => {
            log("refused", None);
            eprintln!("fleet-launch: {error}");
            return Ok(2);
        }
    };
    if storage::ledger(admission, true, "starting", Some(&name)).is_err() {
        eprintln!("fleet-launch: fallback ledger unavailable; not starting");
        return Ok(2);
    }
    let mut lifecycle =
        external_run::register(&spawner_state, args, admission, &name, host, &admitted)?;
    drop(reservation);
    #[cfg(target_os = "linux")]
    let owned_mcp = match super::mcp_config::prepare(&mcp, lifecycle.path()) {
        Ok(config) => config,
        Err(error) => {
            lifecycle.finish("failed", 2, Some("mcp_scope_config"))?;
            log("failed", Some(&name));
            eprintln!("fleet-launch: cannot prepare owned MCP configuration: {error}");
            return Ok(2);
        }
    };
    #[cfg(target_os = "linux")]
    let scoped_arg = owned_mcp.as_ref().map(|path| path.to_string_lossy());
    #[cfg(target_os = "linux")]
    if let Some(arg) = &scoped_arg {
        argv[mcp_index] = arg;
    }
    let launched_ms = storage::epoch_millis();
    if let Some(pin) = &pin {
        pin.revalidate()?;
    }
    #[cfg(target_os = "linux")]
    let mut command = {
        let managed =
            pg_worker_core::run::group_unix::scope_available(super::process::SHARED_SLICE);
        super::process::background_command(argv[0], &argv[1..], managed)
    };
    #[cfg(not(target_os = "linux"))]
    let mut command = {
        let mut command = std::process::Command::new(argv[0]);
        command.args(&argv[1..]);
        command
    };
    let output = pg_worker_core::host_command::child_stdin(&mut command, None)
        .current_dir(&args.cwd)
        .envs(target_env)
        .env("CLAUDE_CODE_AUTO_COMPACT_WINDOW", compact)
        .env("FLEET_SESSION_NAME", &args.role)
        .env("PATH", settings::tool_path(&paths.home))
        .env_remove("FLEET_SESSION_SEQ")
        .env_remove("FLEET_FORWARDED")
        .env_remove("FLEET_DEFER_RECORD")
        .output();
    let output = match output {
        Ok(output) => output,
        Err(_) => {
            lifecycle.finish("failed", 127, Some("launch_unavailable"))?;
            log("failed", Some(&name));
            eprintln!("fleet-launch: launch executable unavailable");
            return Ok(2);
        }
    };
    let stdout = normalize(&String::from_utf8_lossy(&output.stdout));
    let stderr = normalize(&String::from_utf8_lossy(&output.stderr));
    write!(out, "{stdout}")?;
    io::stderr().write_all(stderr.as_bytes())?;
    if !output.status.success() {
        let code = remote::exit_code(&output);
        log("failed", Some(&name));
        lifecycle.finish("failed", code, Some("launch_failed"))?;
        return Ok(code);
    }
    let sid = match identity::session_id(&stdout, &name, launched_ms, &args.cwd, &paths.home)
        .and_then(|id| {
            id.or_else(|| resume.map(|resume| resume.id.clone()))
                .ok_or_else(|| identity::missing_session_detail(&stdout, &stderr).into())
        }) {
        Ok(sid) => sid,
        Err(detail) => {
            if let Some(job) = identity::background_job_id(&stdout) {
                let stopped = process::capture(
                    Command::new(argv[0])
                        .args(["stop", job])
                        .current_dir(&args.cwd)
                        .env("PATH", settings::tool_path(&paths.home))
                        .env_remove("FLEET_FORWARDED"),
                    None,
                    std::time::Duration::from_secs(5),
                )
                .is_ok_and(|output| output.status.success());
                lifecycle.save("background_job_id", json!(job))?;
                lifecycle.save("background_stop_acknowledged", json!(stopped))?;
            }
            let reason = format!("FAILED no session for {name}: {detail}");
            log("failed", Some(&name));
            lifecycle.finish("failed", 2, Some(&reason))?;
            eprintln!("fleet-launch: {reason}");
            return Ok(2);
        }
    };
    if !log("started", Some(&name))
        && storage::ledger(admission, true, "started", Some(&name)).is_err()
    {
        eprintln!("fleet-launch: durable starting row retained; session may be live; do not retry");
    }
    writeln!(out, "fleet-launch: session {name}")?;
    lifecycle.save("session_id", json!(sid))?;
    let spec = storage::publish(
        request,
        paths,
        admission,
        (&mcp, &settings.path),
        &name,
        seq,
        (&lifecycle, Some(&sid)),
    )?;
    settings.follow_collector(&paths.home, &sid, Path::new(&args.cwd));
    storage::setup(paths, &spec, admission.caps.caps, &sid, &name)?;
    writeln!(out, "fleet-launch: started {sid}")?;
    Ok(0)
}
