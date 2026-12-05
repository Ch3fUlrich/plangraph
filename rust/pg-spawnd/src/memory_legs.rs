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
fn configured() -> bool {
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
    let card = &args["card"];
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
    (on && role != "review" && !is_claude(leg)).then(|| project(args))
}
pub(crate) fn applies_configured(args: &Args, leg: &Value) -> Option<String> {
    applies(args, leg, configured())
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
pub(crate) fn block(project: &str, runner: &dyn Runner) -> String {
    let recall = match runner.run(&["brief", "--project", project, "--max-bytes", MAX_BYTES]) {
        Ok((0, out, _)) if out.starts_with("OG-MEMORY RECALL ") => out,
        Ok((_, _, err)) => banner(&reason(&err)),
        Err(cause) => banner(&cause),
    };
    format!(
        "{recall}To remember a durable fact for later runs, append one JSON envelope per line to {SUBMIT_FILE} in the working directory: \
{{\"version\":1,\"project\":\"{project}\",\"kind\":\"Decision|Rule|Convention|Preference\",\"slug\":\"lowercase-with-dashes\",\
\"content\":\"the fact\",\"source\":{{\"type\":\"run\",\"path\":\"file or item\",\"hash\":\"any nonblank id\"}},\"actor\":\"your model\",\"relations\":[]}}. \
A later envelope with the same slug supersedes the earlier one. Never put secrets in it; the launcher submits the file after the run.\n\n"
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
    let text = block(&project, runner);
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
    let file = Path::new(&cwd).join(SUBMIT_FILE);
    if !file.is_file() {
        return;
    }
    let path = file.to_string_lossy().into_owned();
    let result = match runner.run(&["submit", "--project", &project, "--file", &path]) {
        Ok((code, out, err)) => json!({"code":code,
            "report":serde_json::from_str::<Value>(out.trim()).unwrap_or(Value::Null),
            "reason":if code == 0 { Value::Null } else { json!(reason(&err)) }}),
        Err(cause) => json!({"code":null,"reason":cause}),
    };
    record.set("og_memory_submit", result);
}

#[cfg(test)]
#[path = "memory_legs_tests.rs"]
mod tests;
