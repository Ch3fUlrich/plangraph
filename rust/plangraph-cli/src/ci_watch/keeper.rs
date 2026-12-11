mod incident;
pub(crate) use incident::incident_count;

use super::{flake_artifact::Evidence, logs, Result, Task};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::time::Duration;

const PARENT: &str = "plangraph:MAIN-CI-HEALTH";
const LESSONS: &str = "plangraph:LESSONS-ENFORCE";
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Cancellation {
    Closed,
    Open,
    Refused(String),
}

/// Store used to look up and register deferred slices.
pub trait SliceKeeper {
    fn show(&mut self, key: &str) -> Result<Option<Value>>;
    fn create_items(&mut self, items: Vec<Value>) -> Result<()>;
    fn edit_definition(&mut self, key: &str, fields: Value) -> Result<()>;
}
pub(super) trait Keeper {
    fn show(&mut self, key: &str) -> Result<Option<Value>>;
    fn create(&mut self, item: Value) -> CreateResult<()>;
}

pub(super) type CreateResult<T> = std::result::Result<T, CreateFailure>;

#[derive(Debug)]
pub(super) struct CreateFailure {
    message: String,
    permanent: bool,
}

impl From<String> for CreateFailure {
    fn from(message: String) -> Self {
        Self {
            message,
            permanent: false,
        }
    }
}

impl From<&str> for CreateFailure {
    fn from(message: &str) -> Self {
        message.to_owned().into()
    }
}
pub(crate) struct Http {
    agent: ureq::Agent,
    base: String,
    token: String,
}
impl Http {
    /// Preview a create request with the same Keeper endpoint as a normal definition.
    pub(crate) fn check_items(&self, items: &[Value]) -> Result<Vec<String>> {
        let mut response = self
            .agent
            .post(format!("{}/v1/create_items?fmt=json", self.base))
            .header("Authorization", format!("Bearer {}", self.token))
            .config()
            .http_status_as_error(false)
            .build()
            .send_json(serde_json::json!({"items": items, "check": true}))
            .map_err(|_| "keeper define check request failed")?;
        let status = response.status();
        let answer: Value = response
            .body_mut()
            .read_json()
            .map_err(|_| format!("invalid keeper define check response (HTTP {status})"))?;
        if !status.is_success() {
            return Err(match (answer["error"].as_str(), answer["msg"].as_str()) {
                (Some(code), Some(message)) => format!("{code}: {message}"),
                _ => format!("keeper define check returned HTTP {status}"),
            });
        }
        serde_json::from_value(answer["checked"].clone())
            .map_err(|_| "keeper define check response missing checked items".into())
    }

    fn cancel(&mut self, key: &str, reason: &str) -> Result<Cancellation> {
        let mut response = self
            .agent
            .post(format!("{}/v1/cancel?fmt=json", self.base))
            .header("Authorization", format!("Bearer {}", self.token))
            .config()
            .http_status_as_error(false)
            .build()
            .send_json(serde_json::json!({"key": key, "reason": reason}))
            .map_err(|_| "keeper cancel request failed".to_owned())?;
        let status = response.status().as_u16();
        if response.status().is_success() {
            return Ok(Cancellation::Closed);
        }
        let body = refusal_body(&mut response);
        cancel_refusal(status, key, &body)
            .ok_or_else(|| format!("keeper cancel {}", refusal_message(status, &body)))
    }

    /// Submit a batch and retain the keeper's bounded, scrubbed refusal details.
    fn create_checked(&mut self, items: Vec<Value>) -> CreateResult<()> {
        let mut response = self
            .agent
            .post(format!("{}/v1/create_items?fmt=json", self.base))
            .header("Authorization", format!("Bearer {}", self.token))
            .config()
            .http_status_as_error(false)
            .build()
            .send_json(serde_json::json!({"items":items}))
            .map_err(|_| CreateFailure::from("keeper create_items request failed"))?;
        if response.status().is_success() {
            return Ok(());
        }
        let status = response.status().as_u16();
        let body = refusal_body(&mut response);
        Err(CreateFailure {
            message: format!("keeper create_items {}", refusal_message(status, &body)),
            permanent: permanent_refusal(status, &body),
        })
    }
}

/// Read only a small error object. A gateway can return a non-JSON body.
fn refusal_body(response: &mut ureq::http::Response<ureq::Body>) -> Value {
    response
        .body_mut()
        .with_config()
        .limit(4096)
        .read_json()
        .unwrap_or(Value::Null)
}

/// Format a keeper refusal for the durable ledger and single-line logs.
fn refusal_message(status: u16, body: &Value) -> String {
    let field = |key: &str| {
        logs::scrub(body[key].as_str().unwrap_or_default())
            .chars()
            .take(640)
            .map(|character| {
                if character.is_control() {
                    ' '
                } else {
                    character
                }
            })
            .collect::<String>()
    };
    format!("HTTP {status} {} {}", field("error"), field("msg"))
        .trim_end()
        .to_owned()
}

/// Permission and request validation refusals need changed input. A refused token (401) is repaired without it.
fn permanent_refusal(status: u16, body: &Value) -> bool {
    matches!(status, 403 | 413 | 422)
        || (status == 404 && body["error"] == "not_found")
        || (status == 400
            && body["error"]
                .as_str()
                .is_some_and(|code| !matches!(code, "locked" | "unavailable" | "conflict")))
}

/// A missing item is closed. A conflict is final only when the keeper names an unrepairable edge.
fn cancel_refusal(status: u16, key: &str, body: &Value) -> Option<Cancellation> {
    let code = body["error"].as_str();
    if (status, code) == (404, Some("not_found")) {
        return Some(Cancellation::Closed);
    }
    let edge_refusal = (status, code) == (409, Some("conflict"))
        && body["msg"]
            .as_str()
            .and_then(|message| message.strip_prefix(key))
            .is_some_and(|suffix| {
                suffix == " has active dependents"
                    || suffix.starts_with(" has active dependents;")
                    || suffix.starts_with(" has dependents whose edge this cancel cannot repair:")
            });
    (edge_refusal || permanent_refusal(status, body))
        .then(|| Cancellation::Refused(refusal_message(status, body)))
}

impl Keeper for Http {
    fn show(&mut self, key: &str) -> Result<Option<Value>> {
        SliceKeeper::show(self, key)
    }
    fn create(&mut self, item: Value) -> CreateResult<()> {
        self.create_checked(vec![item])
    }
}
impl SliceKeeper for Http {
    /// Revise a slice through the keeper's existing editable definition fields.
    fn edit_definition(&mut self, key: &str, fields: Value) -> Result<()> {
        let mut response = self
            .agent
            .post(format!("{}/v1/edit_definition?fmt=json", self.base))
            .header("Authorization", format!("Bearer {}", self.token))
            .config()
            .http_status_as_error(false)
            .build()
            .send_json(serde_json::json!({"key": key, "fields": fields}))
            .map_err(|_| "keeper edit_definition request failed".to_owned())?;
        if response.status().is_success() {
            return Ok(());
        }
        let status = response.status().as_u16();
        Err(format!(
            "keeper edit_definition {}",
            refusal_message(status, &refusal_body(&mut response))
        ))
    }

    fn show(&mut self, key: &str) -> Result<Option<Value>> {
        match self
            .agent
            .get(format!("{}/v1/show", self.base))
            .query("fmt", "json")
            .query("key", key)
            .header("Authorization", format!("Bearer {}", self.token))
            .call()
        {
            Ok(mut response) => response
                .body_mut()
                .read_json()
                .map(Some)
                .map_err(|_| "invalid keeper response".into()),
            Err(ureq::Error::StatusCode(404)) => Ok(None),
            Err(_) => Err("keeper lookup failed".into()),
        }
    }
    fn create_items(&mut self, items: Vec<Value>) -> Result<()> {
        self.create_checked(items)
            .map_err(|failure| failure.message)
    }
}

/// Checks the fix task and cancels it when a reason is provided.
pub(super) fn cancel_for(
    env: &BTreeMap<String, String>,
    key: &str,
    reason: Option<&str>,
) -> Result<Cancellation> {
    let mut http = http(env)?;
    // A task whose creation reply was lost may not exist: there is nothing to close then.
    match Keeper::show(&mut http, key)? {
        None => Ok(Cancellation::Closed),
        // Already done or cancelled: nothing left to close.
        Some(item) if terminal(&item)? => Ok(Cancellation::Closed),
        Some(_) => match reason {
            Some(reason) => http.cancel(key, reason),
            None => Ok(Cancellation::Open),
        },
    }
}

pub(crate) fn http(env: &BTreeMap<String, String>) -> Result<Http> {
    let base = env.get("PG_URL").ok_or("PG_URL required")?;
    let token_path = env.get("PG_TOKEN_FILE").ok_or("PG_TOKEN_FILE required")?;
    let token = std::fs::read_to_string(token_path).map_err(|_| "cannot read keeper token file")?;
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(30)))
        .build()
        .into();
    Ok(Http {
        agent,
        base: base.trim_end_matches('/').into(),
        token: token.trim().into(),
    })
}

/// Defines the fix item of `task`; the key it is about to create is written to the row in `tasks` first.
pub fn define(
    env: &BTreeMap<String, String>,
    task: &mut Task,
    tasks: &std::path::Path,
) -> Result<bool> {
    let ledger = tasks.with_file_name("create-refusals.json");
    let _lock = crate::atomic::lock(&ledger).map_err(|error| error.to_string())?;
    let mut refusals: BTreeMap<String, String> = super::read(&ledger)?;
    if refusals.contains_key(&task.key) {
        return Ok(false);
    }
    match deliver_with(&mut http(env)?, task, &mut |task| persist_row(tasks, task)) {
        Ok(delivered) => Ok(delivered),
        Err(failure) if failure.permanent => {
            refusals.insert(task.key.clone(), failure.message.clone());
            super::save(&ledger, &refusals)?;
            println!("keeper create refused: {}: {}", task.key, failure.message);
            Ok(false)
        }
        Err(failure) => Err(failure.message),
    }
}

pub(super) fn define_flake(env: &BTreeMap<String, String>, evidence: &Evidence) -> Result<()> {
    ensure_flake(&mut http(env)?, evidence)
}

/// A closed lesson still owns its stable key and all later same-test sightings.
pub(super) fn ensure_flake(keeper: &mut impl Keeper, evidence: &Evidence) -> Result<()> {
    let key = format!("plangraph:{}", evidence.id);
    if keeper.show(&key)?.is_some() {
        return Ok(());
    }
    active_parent(keeper, LESSONS).map_err(|failure| failure.message)?;
    let title = format!("Fix flaky {} test {}", evidence.suite, evidence.test);
    let description = format!(
        "Why: A {} test failed and passed on a same-SHA retry. CI stayed red. \
         Runner {}, run {} attempt {}, SHA {}.\n\
         Logs: {} and {} in {}\n\
         Test: {}\n\
         How: Use both logs to reproduce the nondeterminism, fix its cause and add a regression test.",
        evidence.suite, evidence.runner, evidence.run_id, evidence.attempt, evidence.sha,
        evidence.first_log, evidence.second_log, evidence.artifact_url, evidence.test,
    );
    keeper.create(serde_json::json!({
        "project": "plangraph", "id": evidence.id, "kind": "task", "under": LESSONS,
        "priority": 10, "source": "ci-watch:flake-artifact", "title": contract_text(&title, 200),
        "description": contract_text(&description, 2000),
        "done_criteria": "The test passes five same-head runs, including one full-worker run"
    }))
    .map_err(|failure| failure.message)
}

/// Bootstrap the standing main CI goal before attaching a fix lane to it.
fn ensure_main_goal(keeper: &mut impl Keeper) -> CreateResult<()> {
    if keeper.show(PARENT)?.is_none() {
        keeper.create(serde_json::json!({
            "project": "plangraph", "id": "MAIN-CI-HEALTH", "kind": "goal",
            "title": "Keep the main branch tests green",
            "description": "Why: Failures on main need an owner until CI recovers.\nHow: Attach main CI fix lanes to this goal and close them when main is green.",
            "done_criteria": "Main CI failures reach their fix lanes and green CI settles those lanes.",
            "operator": false,
        }))?;
    }
    active_parent(keeper, PARENT)
}

/// Check the attachment gate before sending a create.
fn active_parent(keeper: &mut impl Keeper, key: &str) -> CreateResult<()> {
    let message = match keeper.show(key)? {
        Some(parent) if !terminal(&parent)? => return Ok(()),
        Some(_) => format!("keeper parent {key} must be active"),
        None => format!("keeper parent {key} is missing"),
    };
    Err(CreateFailure {
        message,
        permanent: true,
    })
}

fn terminal(item: &Value) -> Result<bool> {
    match item["state"].as_str() {
        Some("done" | "cancelled") => Ok(true),
        Some(_) => Ok(false),
        None => Err("keeper response missing state".into()),
    }
}
/// Writes `task` over its row on disk, so the key of an item about to be created is never only in memory.
pub(super) fn persist_row(path: &std::path::Path, task: &Task) -> Result<()> {
    super::update_tasks(path, |rows| {
        rows.insert(task.key.clone(), task.clone());
    })
}
#[cfg(test)]
fn deliver(keeper: &mut impl Keeper, task: &mut Task) -> Result<bool> {
    deliver_with(keeper, task, &mut |_| Ok(())).map_err(|failure| failure.message)
}
/// `before_create` runs with the row's selected key set, right before the keeper is asked to create it.
fn deliver_with(
    keeper: &mut impl Keeper,
    task: &mut Task,
    before_create: &mut dyn FnMut(&Task) -> Result<()>,
) -> CreateResult<bool> {
    let mut key = task.keeper_key.clone().unwrap_or_else(|| task.key.clone());
    let marker = format!("[ci-watch-run:{}]", task.run_id);
    if let Some(item) = keeper.show(&key)? {
        if !terminal(&item)?
            || item["description"]
                .as_str()
                .is_some_and(|d| d.contains(&marker))
        {
            task.keeper_key = Some(key);
            return Ok(true);
        }
        // A later regression gets a successor lane; the local head/test row
        // stays unique. The run suffix is deterministic across lost replies.
        key = format!("{}-R{}", task.key, task.run_id);
        if let Some(item) = keeper.show(&key)? {
            if terminal(&item)?
                && !item["description"]
                    .as_str()
                    .is_some_and(|d| d.contains(&marker))
            {
                return Err("keeper successor is terminal for a different failure".into());
            }
            task.keeper_key = Some(key);
            return Ok(true);
        }
    }
    ensure_main_goal(keeper)?;
    // The key is kept on the row before the create: a reply lost after the item exists must not lose
    // the key the sweep has to close.
    task.keeper_key = Some(key.clone());
    before_create(task)?;
    keeper.create(definition(task, &key))?;
    Ok(true)
}

// Match the keeper's Unicode character caps and credential guard.
// Masking extra path-like matches is safe; the complete ID and excerpt stay local.
fn contract_text(text: &str, cap: usize) -> String {
    let mut text: String = logs::scrub(text).chars().take(cap).collect();
    let word = Regex::new(r"(?i)credential|password|passwd|pwd|login").unwrap();
    let shape = Regex::new(r"\w+/\w{6,}").unwrap();
    loop {
        let words: Vec<_> = word
            .find_iter(&text)
            .map(|m| {
                (
                    text[..m.start()].chars().count(),
                    text[..m.end()].chars().count(),
                )
            })
            .collect();
        let matches: Vec<_> = shape
            .find_iter(&text)
            .filter(|m| {
                let start = text[..m.start()].chars().count();
                let end = text[..m.end()].chars().count();
                words
                    .iter()
                    .any(|(a, b)| *a <= end + 120 && *b + 120 >= start)
            })
            .map(|m| m.range())
            .collect();
        if matches.is_empty() {
            break;
        }
        for range in matches.into_iter().rev() {
            text.replace_range(range, "[REDACTED]");
        }
    }
    text.chars().take(cap).collect()
}
fn definition(task: &Task, key: &str) -> Value {
    let description=format!("Why: CI tests failed on {} (PR {}), run {}.\nHow: Reproduce the failure, fix its cause, and verify the failing test and CI.\n[ci-watch-run:{}]\nJob: {}\nTest: {}\nLocal task: {}\n{}",task.head,task.pr.map(|n|n.to_string()).unwrap_or_else(||"none".into()),task.run_id,task.run_id,contract_text(&task.job,100),contract_text(&task.test,300),task.key,task.excerpt);
    serde_json::json!({
        "project":"plangraph", "id":key.trim_start_matches("plangraph:"),
        "title":contract_text(&format!("Fix CI {} {}",task.head,task.test),200),
        "kind":"lane", "track":"T0", "owner":"unassigned", "estimate_h":1,
        "depends_on":[], "done_criteria":"Failing test passes and CI is green",
        "evidence_kinds":["commit+ci"], "operator":false,"priority":10,
        "under":PARENT, "source":format!("ci-watch:{}",task.run_id),
        "description":contract_text(&description,2000)
    })
}

#[cfg(test)]
mod tests;
