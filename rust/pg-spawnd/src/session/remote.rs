use super::{
    arguments::Arguments,
    paths::{basename, io_text, normalize, read_text, repr, resolve, shell_quote, Paths},
    placement::Host,
    process::capture,
    request::FORWARDED_NUMBERED_RESUME,
    storage::{next_seq, record_path, register_child},
    Caps, Request,
};
use crate::pyjson::preserve_order;
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    fs,
    io::{self, Read, Write},
    os::unix::process::ExitStatusExt,
    path::Path,
    process::{Command, Output},
    time::Duration,
};

const LOADER: &str = "import base64,sys;exec(base64.b64decode(sys.argv[1]))";
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(180);
pub(super) const FORWARDED_DRY_RUN: &str = "--forwarded-dry-run";

// The installed peer still speaks the legacy protocol, including the login shell
// and the single-line bootstrap required by the Windows SSH hop.
const RECEIVER_HEADER: &str = "import json,os,pathlib,subprocess,sys\np=json.load(sys.stdin)\n";
const RECEIVER_BODY: &str = r#"state=pathlib.Path.home()/".local/state/routing/launch"
a=p["argv"]
if "--dry-run" in a:
 sys.exit(subprocess.call([str(root/"bin/fleet-launch")]+a,env=dict(os.environ,FLEET_LOCAL_HOST=p["host"],FLEET_FORWARDED="1")))
if not p["spec"] and "--respawn" in a:
 print("fleet-launch: refused host "+p["host"]+": missing launch spec; no launch",file=sys.stderr)
 sys.exit(2)
env=dict(os.environ,FLEET_LOCAL_HOST=p["host"],FLEET_FORWARDED="1")
if p.get("seq"):
 env["FLEET_SESSION_SEQ"]=str(p["seq"])
state.mkdir(parents=True,exist_ok=True)
prompt=state/(a[0]+".remote-prompt.md")
prompt.write_text(p["prompt"])
mcp=state/(a[0]+".remote-mcp.json")
mcp.write_text(p["mcp"])
a[4]=str(prompt)
if p["spec"]:
 (state/(a[0]+".json")).write_text(json.dumps(p["spec"]))
 if "--session" in a:
  sessions=state/"sessions"
  sessions.mkdir(exist_ok=True)
  (sessions/(a[a.index("--session")+1]+".json")).write_text(json.dumps(p["spec"]))
a += ["--mcp",str(mcp)]
rc=subprocess.call([str(root/"bin/fleet-launch")]+a,env=env)
if rc == 0:
 print("FLEET_REMOTE_SPEC="+(state/(a[0]+".json")).read_text().replace(chr(10), ""))
sys.exit(rc)
"#;

// A numbered resume is handed to Rust on the destination. The legacy receiver
// imports the sender's record and its launcher can assign a new session.
const NUMBERED_RECEIVER: &str = r#"import tempfile
env=dict(os.environ,FLEET_LOCAL_HOST=p["host"],FLEET_FORWARDED="1")
env.setdefault("PLANGRAPH_FLEET_OPS",str(root/"ops"))
a=["pg-spawnd","session",resume_marker]+p["argv"]
def run():
 try:
  return subprocess.run(a,input=p["prompt"],encoding="utf-8",env=env).returncode
 except OSError as e:
  print("fleet-launch: destination Rust launcher unavailable: "+str(e),file=sys.stderr)
  return 2
if "--dry-run" in a:
 sys.exit(run())
with tempfile.TemporaryDirectory(prefix="fleet-resume-") as tmp:
 mcp=pathlib.Path(tmp)/"mcp.json"
 mcp.write_text(p["mcp"],encoding="utf-8")
 a += ["--mcp",str(mcp)]
 rc=run()
if rc == 0:
 state=pathlib.Path(env.get("ROUTING_STATE_DIR") or pathlib.Path.home()/".local/state/routing")
 record=state/"launch"/"sessions"/(p["numbered_writer"]+".json")
 print("FLEET_REMOTE_SPEC="+record.read_text(encoding="utf-8").replace(chr(10),""))
sys.exit(rc)
"#;

/// Read the caller's brief before allocating a sequence or contacting its target.
pub(super) fn read_brief(request: &Request) -> Result<String, String> {
    if let Some(restart) = &request.restart {
        return Ok(restart.prompt.clone());
    }
    let path = Path::new(&request.args.prompt);
    fs::read_to_string(path).map_err(|error| {
        let reason = if error.kind() == io::ErrorKind::NotFound {
            "brief not found"
        } else {
            "brief unreadable"
        };
        format!("{reason}: {}", io_text(&error, path))
    })
}

fn send(request: &Request, paths: &Paths, host: &Host, prompt: String) -> Result<Output, String> {
    let args = &request.args;
    let seq = if args.respawn || args.dry {
        None
    } else {
        Some(next_seq(&paths.state).map_err(|e| io_text(&e, &paths.state.join("session-seq")))?)
    };
    let mut argv = args.raw.clone();
    argv.extend(["--host".into(), host.name().into()]);
    if let Some(restart) = request.restart.as_ref() {
        argv.extend([
            "--card".into(),
            restart.card.to_string_lossy().into_owned(),
            "--handoff".into(),
            restart.handoff.to_string_lossy().into_owned(),
        ]);
        if let Some(caps) = request
            .override_cap
            .as_ref()
            .and_then(Caps::from_value)
            .filter(|_| args.guard.is_none())
        {
            argv.extend([
                "--ctx-guard".into(),
                format!("{},{}", caps.handoff, caps.hard),
            ]);
        }
    }
    let mcp = args
        .option("mcp")
        .filter(|s| !s.is_empty())
        .map_or_else(|| paths.mcp(), Into::into);
    let numbered = request.numbered_writer_name();
    let mut payload = json!({
        "host": host.name(), "argv": argv,
        "spec": if numbered.is_some() { json!({}) } else { request.spec.clone() }, "seq": seq,
        "prompt": prompt,
        "mcp": read_text(&mcp).map_err(|e| io_text(&e, &mcp))?,
    });
    if let Some(name) = numbered {
        payload["numbered_writer"] = json!(name);
    }
    // The path is installation data. The receiver keeps the old bytes when
    // the candidate has the same layout as the installed fleet launcher.
    let router = paths.remote_router()?;
    let suffix = if args.dry && numbered.is_none() {
        format!(
            "PLANGRAPH_FLEET_OPS=\"$HOME\"/{} pg-spawnd session {FORWARDED_DRY_RUN}",
            shell_quote(&format!("{router}/ops"))
        )
    } else {
        let router = serde_json::to_string(&router).expect("serialize path string");
        let receiver = format!("{RECEIVER_HEADER}root=pathlib.Path.home()/{router}\n");
        let receiver = if numbered.is_some() {
            let marker =
                serde_json::to_string(FORWARDED_NUMBERED_RESUME).expect("serialize marker");
            format!("{receiver}resume_marker={marker}\n{NUMBERED_RECEIVER}")
        } else {
            receiver + RECEIVER_BODY
        };
        format!(
            "python3 -c {} {}",
            shell_quote(LOADER),
            STANDARD.encode(receiver)
        )
    };
    let mut command = host.bash(&suffix).map_err(|e| e.to_string())?;
    transmit(
        &mut command,
        preserve_order(&payload).as_bytes(),
        LAUNCH_TIMEOUT,
    )
}

#[derive(Deserialize)]
struct Preview {
    host: String,
    argv: Vec<String>,
    prompt: String,
    mcp: String,
}

/// Preview with private prompt and MCP files scoped to the destination invocation.
pub(super) fn preview(reader: impl Read, out: &mut dyn Write) -> io::Result<i32> {
    let limit = crate::record_file::MAX_RECORD_BYTES;
    let mut raw = Vec::new();
    reader.take(limit + 1).read_to_end(&mut raw)?;
    if raw.len() as u64 > limit {
        return Err(io::Error::other(
            "forwarded preview exceeds the input size limit",
        ));
    }
    let Preview {
        host,
        argv,
        prompt,
        mcp,
    } = serde_json::from_slice(&raw)?;
    let mut args = Arguments::parse(argv)
        .ok()
        .filter(|args| args.dry && args.option("host") == Some(host.as_str()))
        .ok_or_else(|| io::Error::other("invalid forwarded preview arguments"))?;
    let mut brief = tempfile::NamedTempFile::new()?;
    let mut config = tempfile::NamedTempFile::new()?;
    brief.write_all(prompt.as_bytes())?;
    config.write_all(mcp.as_bytes())?;
    args.raw[args.prompt_index] = brief.path().to_string_lossy().into_owned();
    let output = capture(
        Command::new(std::env::current_exe()?)
            .arg("session")
            .args(args.raw)
            .arg("--mcp")
            .arg(config.path())
            .env("FLEET_FORWARDED", "1")
            .env("FLEET_LOCAL_HOST", host),
        None,
        LAUNCH_TIMEOUT,
    )?;
    out.write_all(&output.stdout)?;
    io::stderr().write_all(&output.stderr)?;
    Ok(exit_code(&output))
}

fn transmit(
    command: &mut std::process::Command,
    payload: &[u8],
    timeout: Duration,
) -> Result<Output, String> {
    capture(command, Some(payload), timeout).map_err(|error| {
        if error.kind() == io::ErrorKind::TimedOut {
            let argv = std::iter::once(command.get_program())
                .chain(command.get_args())
                .map(|arg| repr(&arg.to_string_lossy()))
                .collect::<Vec<_>>()
                .join(", ");
            let seconds = timeout.as_secs_f64();
            format!("Command '[{argv}]' timed out after {seconds} seconds")
        } else {
            io_text(&error, Path::new("ssh"))
        }
    })
}

pub(super) fn launch(
    request: &Request,
    paths: &Paths,
    host: &Host,
    prompt: Option<String>,
    out: &mut dyn Write,
) -> io::Result<i32> {
    let prompt = match prompt.map_or_else(|| read_brief(request), Ok) {
        Ok(prompt) => prompt,
        Err(reason) => {
            eprintln!("fleet-launch: {reason}");
            return Ok(2);
        }
    };
    let output = match send(request, paths, host, prompt) {
        Ok(output) => output,
        Err(error) => {
            eprintln!(
                "fleet-launch: host {} launch uncertain; do not retry: {error}",
                host.name()
            );
            return Ok(2);
        }
    };
    let stdout = normalize(&String::from_utf8_lossy(&output.stdout));
    if output.status.success() && !request.args.dry {
        // An older destination can exit successfully despite failing to resolve its launch.
        if let Some(name) = stdout.lines().find_map(|line| {
            line.strip_prefix("fleet-launch: started-unknown ")
                .filter(|name| basename(name))
        }) {
            io::stderr()
                .write_all(normalize(&String::from_utf8_lossy(&output.stderr)).as_bytes())?;
            eprintln!("fleet-launch: FAILED no session for {name}: remote launcher reported an unresolved session");
            return Ok(2);
        }
    }
    let mut forwarded = String::new();
    for line in stdout.lines() {
        if let Some(data) = line.strip_prefix("FLEET_REMOTE_SPEC=") {
            let mut spec: Value = serde_json::from_str(data)?;
            if !spec.is_object() {
                return Err(io::Error::other("invalid remote launch spec"));
            }
            mirror(request, paths, host, &mut spec)?;
        } else {
            forwarded.push_str(line);
            forwarded.push('\n');
        }
    }
    write!(out, "{forwarded}")?;
    io::stderr().write_all(normalize(&String::from_utf8_lossy(&output.stderr)).as_bytes())?;
    Ok(exit_code(&output))
}

fn mirror(request: &Request, paths: &Paths, host: &Host, spec: &mut Value) -> io::Result<()> {
    spec["host"] = json!(host.name());
    if let Some(reason) = host.reason() {
        spec["placement_reason"] = json!(reason);
    }
    let target = record_path(request);
    fs::create_dir_all(paths.state.join("launch"))?;
    fs::write(&target, preserve_order(spec))?;
    if let Some(name) = spec["session_name"].as_str().filter(|n| basename(n)) {
        let mut snapshot = spec.clone();
        snapshot["prompt_file"] = json!(resolve(Path::new(&request.args.prompt)));
        let dir = paths.state.join("launch/sessions");
        fs::create_dir_all(&dir)?;
        fs::write(dir.join(format!("{name}.json")), preserve_order(&snapshot))?;
        if target == request.spec_path {
            register_child(&paths.state, name, spec);
        }
    }
    Ok(())
}

pub(super) fn exit_code(output: &Output) -> i32 {
    output
        .status
        .code()
        .unwrap_or_else(|| -output.status.signal().unwrap_or(1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn forward_timeout_keeps_the_transport_command_in_the_diagnostic() {
        let error = transmit(
            Command::new("/usr/bin/sleep").arg("10"),
            b"{}",
            Duration::from_millis(20),
        )
        .unwrap_err();
        assert_eq!(LAUNCH_TIMEOUT, Duration::from_secs(180));
        assert_eq!(
            error,
            "Command '['/usr/bin/sleep', '10']' timed out after 0.02 seconds"
        );
    }
}
