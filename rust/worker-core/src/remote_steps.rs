//! A shell-free step runner: one JSON plan, steps run as argv, one exit code.
//!
//! `pg-spawnd steps` reads a [`Plan`] on stdin. The WSL hop carries it because
//! `wsl.exe --exec` runs no shell and the steps need ordering, an environment file,
//! file writes, a commit-presence fallback and a bracketed receipt.
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Instant,
};

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    /// Load the guest's missing Keeper connection settings and host identity.
    #[serde(default)]
    pub host_env_defaults: bool,
    /// KEY=VALUE lines (optional `export`, quotes, `#` comments) applied to every step.
    #[serde(default)]
    pub env_file: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    /// Run every step and keep the first failing code; the default stops at the first failure.
    #[serde(default)]
    pub keep_going: bool,
    pub steps: Vec<Step>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    #[serde(default)]
    pub argv: Option<Vec<String>>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Text fed to the step's stdin, or the content of a `write_file`.
    #[serde(default)]
    pub stdin_text: Option<String>,
    /// Binary content as hex, for `write_file`.
    #[serde(default)]
    pub stdin_hex: Option<String>,
    #[serde(default)]
    pub write_file: Option<WriteFile>,
    #[serde(default)]
    pub ensure_commit: Option<EnsureCommit>,
    #[serde(default)]
    pub receipt: Option<Receipt>,
    /// Working directory of this step, replacing the plan's.
    #[serde(default)]
    pub cwd: Option<String>,
    /// Exit code reported when this step fails, in place of the step's own.
    #[serde(default)]
    pub fail_code: Option<i32>,
    /// Send the step's stderr into the same stream as its stdout, so a caller that keeps
    /// the output (a check role's tail, a named preflight failure) sees both in order.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub merge_stderr: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WriteFile {
    pub path: String,
    pub mode: u32,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnsureCommit {
    pub sha: String,
    pub fetch_argv: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub begin: String,
    pub end: String,
}

/// The `KEY=VALUE` pairs of an environment file; a line that is not one is an error.
pub fn parse_env_file(text: &str) -> Result<Vec<(String, String)>, String> {
    let mut pairs = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line).trim_start();
        let (key, value) = line.split_once('=').ok_or("env file line without =")?;
        if key.is_empty()
            || key.as_bytes()[0].is_ascii_digit()
            || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err("env file key invalid".into());
        }
        let value = value.trim();
        let value = match value.as_bytes() {
            [q @ (b'"' | b'\''), .., last] if q == last && value.len() >= 2 => {
                &value[1..value.len() - 1]
            }
            _ => value,
        };
        pairs.push((key.to_owned(), value.to_owned()));
    }
    Ok(pairs)
}

fn host_env_defaults() -> Result<Vec<(String, String)>, String> {
    let missing: Vec<_> = [
        "PG_URL",
        "PG_TOKEN_FILE",
        "PLANGRAPH_HOST_NAME",
        "CLAUDE_CODE_SHELL",
    ]
    .into_iter()
    .filter(|key| env::var_os(key).is_none())
    .collect();
    if missing.is_empty() {
        return Ok(Vec::new());
    }
    let path = env::var_os("PLANGRAPH_ENV_FILE")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os("XDG_CONFIG_HOME")
                .filter(|root| !root.is_empty())
                .map(PathBuf::from)
                .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
                .map(|root| root.join("plangraph/plangraph.env"))
        });
    let Some(path) = path else {
        return Ok(Vec::new());
    };
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => return Err("guest plangraph.env is unreadable".into()),
    };
    let mut pairs = parse_env_file(&text)?;
    pairs.retain(|(key, _)| missing.contains(&key.as_str()));
    for (key, value) in &pairs {
        if value.contains('\0')
            || (key == "PG_TOKEN_FILE" && !Path::new(&expand_home(value)).is_absolute())
        {
            return Err("invalid guest plangraph.env value".into());
        }
    }
    Ok(pairs)
}

fn decode_hex(text: &str) -> Result<Vec<u8>, String> {
    fn nibble(byte: u8) -> Result<u8, String> {
        char::from(byte)
            .to_digit(16)
            .map(|d| d as u8)
            .ok_or_else(|| "hex content has a non-hex byte".to_owned())
    }
    let bytes = text.as_bytes();
    if !bytes.len().is_multiple_of(2) {
        return Err("hex content has odd length".into());
    }
    bytes
        .chunks(2)
        .map(|pair| Ok(nibble(pair[0])? << 4 | nibble(pair[1])?))
        .collect()
}

/// `~/x` means `$HOME/x`, as a login shell would have read it; any other text is unchanged.
pub fn expand_home(text: &str) -> String {
    match (text.strip_prefix("~/"), std::env::var("HOME")) {
        (Some(rest), Ok(home)) if !home.is_empty() => {
            format!("{}/{rest}", home.trim_end_matches('/'))
        }
        _ => text.to_owned(),
    }
}

fn command(
    argv: &[String],
    env: &[(String, String)],
    cwd: Option<&Path>,
) -> Result<Command, String> {
    let (program, args) = argv.split_first().ok_or("empty argv")?;
    let mut cmd = Command::new(expand_home(program));
    cmd.args(args.iter().map(|a| expand_home(a)))
        .envs(env.iter().map(|(k, v)| (k, expand_home(v))));
    if let Some(cwd) = cwd {
        cmd.current_dir(cwd);
    }
    Ok(cmd)
}

/// Run one argv; its stdout is copied to `out` so receipts and output stay in order.
/// With `merge_stderr`, stderr shares that pipe; otherwise it stays the caller's stderr.
fn run_argv(
    argv: &[String],
    env: &[(String, String)],
    cwd: Option<&Path>,
    stdin: Option<&[u8]>,
    merge_stderr: bool,
    out: &mut dyn Write,
) -> Result<i32, String> {
    let mut cmd = command(argv, env, cwd)?;
    cmd.stdin(if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    let mut merged = None;
    if merge_stderr {
        let (reader, writer) = io::pipe().map_err(|e| e.to_string())?;
        let stderr = writer.try_clone().map_err(|e| e.to_string())?;
        cmd.stdout(writer).stderr(stderr);
        merged = Some(reader);
    } else {
        cmd.stdout(Stdio::piped());
    }
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    // The Command keeps the pipe's write ends; drop it so the reader sees end of file.
    drop(cmd);
    let writer = stdin.map(|bytes| (child.stdin.take(), bytes.to_vec()));
    let mut stdout: Box<dyn io::Read> = match merged {
        Some(reader) => Box::new(reader),
        None => Box::new(child.stdout.take().ok_or("no stdout")?),
    };
    let feeder = writer.and_then(|(pipe, bytes)| {
        pipe.map(|mut pipe| std::thread::spawn(move || pipe.write_all(&bytes)))
    });
    let copied = io::copy(&mut stdout, out);
    if let Some(feeder) = feeder {
        let _ = feeder.join();
    }
    out.flush().map_err(|e| e.to_string())?;
    copied.map_err(|e| e.to_string())?;
    let status = child.wait().map_err(|e| e.to_string())?;
    Ok(status.code().unwrap_or(1))
}

#[cfg(not(unix))]
fn write_file(_: &WriteFile, _: Option<&Path>, _: &[u8]) -> Result<(), String> {
    Err("write_file needs a Unix host".into())
}

#[cfg(unix)]
fn write_file(spec: &WriteFile, cwd: Option<&Path>, content: &[u8]) -> Result<(), String> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let path = Path::new(&expand_home(&spec.path)).to_path_buf();
    let path = match cwd {
        Some(cwd) if path.is_relative() => cwd.join(path),
        _ => path,
    };
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(spec.mode)
        .open(&path)
        .map_err(|e| e.to_string())?;
    // The creation mode is masked by the process umask; the plan's mode is exact.
    file.set_permissions(fs::Permissions::from_mode(spec.mode))
        .map_err(|e| e.to_string())?;
    file.write_all(content).map_err(|e| e.to_string())
}

fn run_step(
    step: &Step,
    env: &[(String, String)],
    cwd: Option<&Path>,
    out: &mut dyn Write,
) -> Result<i32, String> {
    let mut env = env.to_vec();
    env.extend(step.env.iter().map(|(k, v)| (k.clone(), v.clone())));
    let step_cwd = step.cwd.as_deref().map(expand_home);
    let cwd = step_cwd.as_deref().map(Path::new).or(cwd);
    let code = run_action(step, &env, cwd, out).unwrap_or_else(|error| {
        eprintln!("step failed: {error}");
        1
    });
    Ok(match step.fail_code {
        Some(replacement) if code != 0 => replacement,
        _ => code,
    })
}

fn run_action(
    step: &Step,
    env: &[(String, String)],
    cwd: Option<&Path>,
    out: &mut dyn Write,
) -> Result<i32, String> {
    let env = env.to_vec();
    let merge = step.merge_stderr;
    let content = match (&step.stdin_text, &step.stdin_hex) {
        (_, Some(hex)) => Some(decode_hex(hex)?),
        (Some(text), None) => Some(text.clone().into_bytes()),
        (None, None) => None,
    };
    if let Some(spec) = &step.write_file {
        write_file(spec, cwd, content.as_deref().unwrap_or_default())?;
        return Ok(0);
    }
    if let Some(ensure) = &step.ensure_commit {
        let present = [
            "git",
            "cat-file",
            "-e",
            &format!("{}^{{commit}}", ensure.sha),
        ]
        .map(String::from);
        if run_argv(&present, &env, cwd, None, merge, out)? == 0 {
            return Ok(0);
        }
        let fetched = run_argv(&ensure.fetch_argv, &env, cwd, None, merge, out)?;
        return Ok(if fetched == 0 {
            run_argv(&present, &env, cwd, None, merge, out)?
        } else {
            fetched
        });
    }
    let argv = step.argv.as_deref().ok_or("step has no action")?;
    if let Some(receipt) = &step.receipt {
        writeln!(out, "{}", receipt.begin).map_err(|e| e.to_string())?;
        out.flush().map_err(|e| e.to_string())?;
        let code = run_argv(argv, &env, cwd, content.as_deref(), merge, out);
        writeln!(out, "\n{}", receipt.end).map_err(|e| e.to_string())?;
        out.flush().map_err(|e| e.to_string())?;
        return code;
    }
    run_argv(argv, &env, cwd, content.as_deref(), merge, out)
}

/// One executed step: its plan position, exit code and wall seconds.
#[derive(Debug, Clone, PartialEq)]
pub struct StepReport {
    pub index: usize,
    pub code: i32,
    pub seconds: f64,
}

/// The plan's exit code and the steps that actually ran (a stop leaves later steps out).
#[derive(Debug, Clone, PartialEq)]
pub struct RunReport {
    pub exit_code: i32,
    pub steps: Vec<StepReport>,
}

/// Run the plan; the result is the exit code (the first failing step's, else 0).
/// A step that cannot start or a bad env file counts as code 1 and is reported on stderr.
pub fn run(plan: &Plan, out: &mut dyn Write) -> i32 {
    run_collect(plan, out).exit_code
}

/// Run the plan and report every executed step, so a caller can bind a receipt to each one.
pub fn run_collect(plan: &Plan, out: &mut dyn Write) -> RunReport {
    let mut env = if plan.host_env_defaults {
        match host_env_defaults() {
            Ok(pairs) => pairs,
            Err(error) => {
                eprintln!("host environment: {error}");
                return RunReport {
                    exit_code: 1,
                    steps: Vec::new(),
                };
            }
        }
    } else {
        Vec::new()
    };
    if let Some(path) = &plan.env_file {
        match fs::read_to_string(expand_home(path))
            .map_err(|e| e.to_string())
            .and_then(|text| parse_env_file(&text))
        {
            Ok(pairs) => env.extend(pairs),
            Err(error) => {
                eprintln!("env file: {error}");
                return RunReport {
                    exit_code: 1,
                    steps: Vec::new(),
                };
            }
        }
    }
    let cwd_text = plan.cwd.as_deref().map(expand_home);
    let cwd = cwd_text.as_deref().map(Path::new);
    if let Some(dir) = cwd {
        if !dir.is_dir() {
            eprintln!("cwd is not a directory");
            return RunReport {
                exit_code: 1,
                steps: Vec::new(),
            };
        }
    }
    let mut first_failure = 0;
    let mut steps = Vec::new();
    for (index, step) in plan.steps.iter().enumerate() {
        let started = Instant::now();
        let code = run_step(step, &env, cwd, out).unwrap_or_else(|error| {
            eprintln!("step failed: {error}");
            1
        });
        steps.push(StepReport {
            index,
            code,
            seconds: started.elapsed().as_secs_f64(),
        });
        if code != 0 {
            if first_failure == 0 {
                first_failure = code;
            }
            if !plan.keep_going {
                break;
            }
        }
    }
    RunReport {
        exit_code: first_failure,
        steps,
    }
}

/// Parse a plan from JSON text.
pub fn parse(text: &str) -> Result<Plan, String> {
    serde_json::from_str(text).map_err(|e| e.to_string())
}

/// Read the plan from `input`, run it into `out` and return its exit code.
pub fn execute(mut input: impl io::Read, out: &mut dyn Write) -> Result<i32, String> {
    let mut text = String::new();
    input.read_to_string(&mut text).map_err(|e| e.to_string())?;
    Ok(run(&parse(&text)?, out))
}
