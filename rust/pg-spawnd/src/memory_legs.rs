//! Shared memory for non-Claude legs without MCP (OG-MEM-LEGS).
//!
//! Off unless `PLANGRAPH_OG_MEMORY_LEGS=on` or `og_memory_legs: "on"` in
//! reliability.json; setting it off is the rollback. When on, a non-review run on
//! a non-Claude leg gets a bounded `og-memory brief` prepended to its prompt (an
//! outage banner when recall fails), and after a completed run the launcher
//! submits `.og-memory/remember.jsonl` from the run directory through
//! `og-memory submit`. Both calls go through the same og-memory CLI as every
//! other host; the leg gains no MCP tool, argv entry, env entry or credential.
use crate::{launch::LaunchSpec, placement::Args};
use pg_worker_core::run::record::RunRecord;
use serde_json::{json, Value};
use std::{
    io::Read,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

pub(crate) const ENV: &str = "PLANGRAPH_OG_MEMORY_LEGS";
pub(crate) const SUBMIT_FILE: &str = ".og-memory/remember.jsonl";
pub(crate) const RECORD_PROJECT: &str = "og_memory_project";
/// Every family spelling a Claude leg carries: the planner's write legs use
/// `claude` (src/plangraph/planner/legs.py) while review records use `anthropic`.
pub(crate) const CLAUDE_FAMILIES: [&str; 2] = ["claude", "anthropic"];
const MAX_BYTES: &str = "6000";
const TIMEOUT: Duration = Duration::from_secs(20);

pub(crate) fn enabled(env: Option<&str>, config: &Value) -> bool {
    env.or_else(|| config["og_memory_legs"].as_str()) == Some("on")
}
/// Read the host setting before starting writer-graph operations.
pub(crate) fn configured() -> bool {
    let config = std::fs::read(crate::prompt::config_root().join("reliability.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(Value::Null);
    enabled(std::env::var(ENV).ok().as_deref(), &config)
}

fn slug(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_owned()
}

/// Memory scope of a run: the project prefix of the card key, else the folder
/// name of the card's repository, else global only.
pub(crate) fn project(args: &Args) -> String {
    card_project(&args["card"])
}

/// Derive a project slug from the same card data for every launch path.
pub(crate) fn card_project(card: &Value) -> String {
    let from_key = card["key"]
        .as_str()
        .and_then(|k| k.split_once(':'))
        .map(|(p, _)| slug(p));
    let from_repo = || {
        card.get("repo")
            .or_else(|| card["diff_ref"].get("repo"))
            .and_then(Value::as_str)
            .and_then(|r| r.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next())
            .map(slug)
    };
    from_key
        .filter(|s| !s.is_empty())
        .or_else(from_repo)
        .filter(|s| !s.is_empty() && !s.starts_with("routing-"))
        .unwrap_or_else(|| "global".into())
}

/// Whether the leg is Claude: Claude already has the MCP read path and must not
/// also get the non-MCP brief and submit.
fn is_claude(leg: &Value) -> bool {
    leg["family"]
        .as_str()
        .is_some_and(|family| CLAUDE_FAMILIES.contains(&family))
}

/// The project whose memory this run uses, when the integration applies to it.
pub(crate) fn applies(args: &Args, leg: &Value, on: bool) -> Option<String> {
    let role = args
        .get("role")
        .and_then(Value::as_str)
        .unwrap_or("implement");
    if on && role != "review" && !is_claude(leg) {
        return public_scope(&project(args));
    }
    None
}
pub(crate) fn applies_configured(args: &Args, leg: &Value) -> Option<String> {
    applies(args, leg, configured())
}

/// Use only a public project scope for a project-bound writer.
pub(crate) fn public_scope(project: &str) -> Option<String> {
    let registry = crate::worker_liveness::registry_path()
        .ok()
        .and_then(|path| std::fs::read_to_string(path).ok());
    public_project(project, registry.as_deref()).then(|| project.to_owned())
}

fn public_project(project: &str, registry: Option<&str>) -> bool {
    let registry = match registry {
        Some(text) => match serde_json::from_str::<Value>(text) {
            Ok(value) if value.is_object() => value,
            _ => return false,
        },
        None => Value::Null,
    };
    pg_worker_core::host_projection::public_repo_ids(&registry)
        .is_ok_and(|repos| repos.contains(project))
}

/// Runs the og-memory CLI. Tests substitute a fake.
pub(crate) trait Runner {
    fn run(&self, args: &[&str]) -> Result<(i32, String, String), String>;
}
pub(crate) struct Cli;
impl Runner for Cli {
    fn run(&self, args: &[&str]) -> Result<(i32, String, String), String> {
        let bin = std::env::var("PLANGRAPH_OG_MEMORY_BIN").unwrap_or_else(|_| "og-memory".into());
        let mut child = Command::new(bin)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|_| "OgMemoryMissing".to_string())?;
        let deadline = Instant::now() + TIMEOUT;
        let status = loop {
            if let Some(status) = child.try_wait().map_err(|_| "OgMemoryWait")? {
                break status;
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err("OgMemoryTimeout".into());
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        let mut out = String::new();
        let mut err = String::new();
        let _ = child.stdout.take().map(|mut s| s.read_to_string(&mut out));
        let _ = child.stderr.take().map(|mut s| s.read_to_string(&mut err));
        Ok((status.code().unwrap_or(1), out, err))
    }
}

fn reason(text: &str) -> String {
    let word: String = text
        .trim()
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric())
        .take(60)
        .collect();
    if word.is_empty() {
        "Unavailable".into()
    } else {
        word
    }
}

/// The text prepended to a run's prompt. A failed recall says so; it never
/// looks like an empty, successful one.
pub(crate) fn block(project: &str, file: &Path, runner: &dyn Runner) -> String {
    let recall = match runner.run(&["brief", "--project", project, "--max-bytes", MAX_BYTES]) {
        Ok((0, out, _)) if out.starts_with("OG-MEMORY RECALL ") => out,
        Ok((_, _, err)) => banner(&reason(&err)),
        Err(cause) => banner(&cause),
    };
    format!(
        "{recall}To remember a durable fact for later runs, append one JSON envelope per line to `{}`: \
{{\"version\":1,\"project\":\"{project}\",\"kind\":\"Decision|Rule|Convention|Preference\",\"slug\":\"lowercase-with-dashes\",\
\"content\":\"the fact\",\"source\":{{\"type\":\"run\",\"path\":\"file or item\",\"hash\":\"any nonblank id\"}},\"actor\":\"your model\",\"relations\":[]}}. \
A later envelope with the same slug supersedes the earlier one. Include public facts only. Keep private project names, paths, hostnames and secrets out of the file. The launcher submits it after the run.\n\n",
        file.display()
    )
}
fn banner(cause: &str) -> String {
    format!("OG-MEMORY RECALL UNAVAILABLE ({cause}): shared memory was not loaded for this run; the absence of a fact here is not evidence.\n")
}

/// Prepend the recall block when the integration applies. A prompt carrier that
/// cannot be rewritten leaves the prompt unchanged and records a warning.
pub(crate) fn inject(
    args: &Args,
    leg: &Value,
    launch: &mut LaunchSpec,
    on: bool,
    runner: &dyn Runner,
) {
    let Some(project) = applies(args, leg, on) else {
        return;
    };
    if launch.prompt.is_none() {
        return;
    }
    let text = block(&project, Path::new(SUBMIT_FILE), runner);
    if crate::prompt_prefix::prepend(launch, &text).is_err() {
        launch
            .warnings
            .get_or_insert_with(Vec::new)
            .push("og-memory recall not injected: prompt carrier not rewritable".into());
    }
}
pub(crate) fn inject_configured(args: &Args, leg: &Value, launch: &mut LaunchSpec) {
    inject(args, leg, launch, configured(), &Cli);
}

/// After a completed run: submit the run's envelope file and record the result.
pub(crate) fn after_run(record: &mut RunRecord, runner: &dyn Runner) {
    let (Some(project), Some(cwd)) = (
        record
            .get(RECORD_PROJECT)
            .and_then(Value::as_str)
            .map(str::to_owned),
        record.get("cwd").and_then(Value::as_str).map(str::to_owned),
    ) else {
        return;
    };
    if let Some(result) = submission(&project, Path::new(&cwd), runner) {
        record.set("og_memory_submit", result);
    }
}

/// Submit the relative envelope file used by ordinary writer launches.
fn submission(project: &str, cwd: &Path, runner: &dyn Runner) -> Option<Value> {
    let file = cwd.join(SUBMIT_FILE);
    file.is_file().then_some(())?;
    submit_file(project, &file, runner)
}

/// Hand the CLI a bounded snapshot of the native run's retained envelope file.
pub(crate) fn native_submission(project: &str, file: &Path, runner: &dyn Runner) -> Option<Value> {
    const MAX_BYTES: u64 = 1024 * 1024;
    let input = match pg_spawnd::record_file::open_record(file) {
        Ok(input) => input,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(_) => return Some(json!({"code":null,"reason":"FileUnreadable"})),
    };
    let snapshot = || -> std::io::Result<_> {
        let mut snapshot = tempfile::NamedTempFile::new()?;
        let copied = std::io::copy(&mut input.take(MAX_BYTES + 1), snapshot.as_file_mut())?;
        Ok((snapshot, copied))
    };
    match snapshot() {
        Ok((snapshot, copied)) if copied <= MAX_BYTES => {
            submit_file(project, snapshot.path(), runner)
        }
        Ok(_) => Some(json!({"code":null,"reason":"InputTooLarge"})),
        Err(_) => Some(json!({"code":null,"reason":"FileUnreadable"})),
    }
}

/// Submit public envelopes through the one verified memory writer.
fn submit_file(project: &str, file: &Path, runner: &dyn Runner) -> Option<Value> {
    let project = public_scope(project)?;
    let path = file.to_str()?;
    Some(
        match runner.run(&["submit", "--project", &project, "--file", path]) {
            Ok((code, out, err)) => json!({"code":code,
            "report":serde_json::from_str::<Value>(out.trim()).unwrap_or(Value::Null),
            "reason":if code == 0 { Value::Null } else { json!(reason(&err)) }}),
            Err(cause) => json!({"code":null,"reason":cause}),
        },
    )
}

#[cfg(test)]
#[path = "memory_legs_tests.rs"]
mod tests;
