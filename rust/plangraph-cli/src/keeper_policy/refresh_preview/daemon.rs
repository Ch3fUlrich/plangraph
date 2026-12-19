//! Run scoped automatic closes inside Keeper's existing authenticated writer.
use super::{installation, repos, scope, Ledger, Object, Options, Python, Result, Session};
use pg_worker_core::{lockfile, run::record_io};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Settings {
    config: PathBuf,
    cursor_state: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    apply: bool,
    require_seats: Option<bool>,
    #[serde(default)]
    full: bool,
    #[serde(default)]
    since: BTreeMap<String, String>,
}

/// Start the installed Keeper daemon with the regular config, locks, and authentication.
pub(in crate::keeper_policy) fn serve(args: &[String]) -> i32 {
    let result = (|| {
        let mut settings = BTreeMap::new();
        let (pairs, remainder) = args.as_chunks::<2>();
        for pair in pairs {
            if !matches!(pair[0].as_str(), "--config" | "--cursor-state" | "--python")
                || settings
                    .insert(pair[0].as_str(), PathBuf::from(&pair[1]))
                    .is_some()
            {
                return Err("invalid Keeper daemon arguments".into());
            }
        }
        if !remainder.is_empty() {
            return Err("expected a value for the Keeper daemon option".into());
        }
        let python = settings.remove("--python");
        let settings = Settings {
            config: settings
                .remove("--config")
                .ok_or("Keeper daemon requires --config")?,
            cursor_state: settings
                .remove("--cursor-state")
                .ok_or("Keeper daemon requires --cursor-state")?,
        };
        let mut options = options(&settings, false);
        options.python = python;
        let executable = installation::interpreter(&options)?;
        let py = Python::new(&installation::shared_library(&executable)?, &executable)?;
        installation::validate_prefix(&py, &py.module("sys")?, &executable)?;
        let config = py.module("plangraph.keeper.config")?.method(
            "load_config",
            &[&py.text(&settings.config.to_string_lossy())?],
        )?;
        let ready = py.daemon_ready(&py.json(&settings)?)?;
        let result = py
            .module("plangraph.keeper.daemon")?
            .attr("run")?
            .call(&[&config], &[("ready", &ready)])?
            .decode_json::<i32>();
        result
    })();
    result.unwrap_or_else(|error| {
        eprintln!("keeper-policy serve-merge-refresh: {error}");
        1
    })
}

fn options(settings: &Settings, full: bool) -> Options {
    Options {
        project: String::new(),
        store: settings.config.clone(),
        python: None,
        cursors: BTreeMap::new(),
        retry_keys: BTreeSet::new(),
        full,
        cursor_state: None,
    }
}

/// Delegate the existing control verbs and provide a separate authenticated native pass.
pub(super) fn control<'py>(
    py: &'py Python,
    server: &Object<'py>,
    settings: &Object<'py>,
    action: &Object<'py>,
) -> Result<Object<'py>> {
    let request = action.decode_json::<Request>()?;
    let settings = settings.decode_json::<Settings>()?;
    if request.full && !request.since.is_empty() {
        return Err("a full rebuild does not take cursor seeds".into());
    }
    if request.apply && !request.since.is_empty() {
        return Err("apply bootstrap requires a full rebuild".into());
    }
    let lock = server.attr("lock")?;
    let manager = py
        .module("plangraph.keeper.timing")?
        .method("outside_request_lock", &[&lock])?;
    let result = py.with(&manager, |_| run_pass(py, server, &settings, request));
    py.json(&match result {
        Ok(report) => report,
        Err(error) => json!({"scan": "failed", "within_budget": false, "reason": pg_worker_core::redact::redact(&error)}),
    })
}

fn run_pass(
    py: &Python,
    server: &Object<'_>,
    settings: &Settings,
    mut request: Request,
) -> Result<Value> {
    let mut options = options(settings, request.full);
    let _run = if request.apply {
        Some(lock_pass(&settings.cursor_state)?)
    } else {
        None
    };
    let ledger = Ledger::read(&settings.cursor_state)?;
    options.cursors = std::mem::take(&mut request.since);
    if !options.full {
        options.resume_cursor(&ledger)?;
    }
    let scratch;
    let session = if request.apply {
        Session::with_server(py, server)?
    } else {
        let mut config: Value = serde_json::from_slice(
            &fs::read(&settings.config).map_err(|_| "cannot read Keeper config")?,
        )
        .map_err(|_| "invalid Keeper config")?;
        if !config.is_object() {
            return Err("invalid Keeper config".into());
        }
        scratch = tempfile::tempdir().map_err(|_| "cannot create private Keeper refs")?;
        repos::Repositories::new(scratch.path()).project(&mut config)?;
        Session::new(py, &settings.config, &config)?
    };
    let failure = py.capture_scan_failures(&session.refresh)?;
    let started = std::time::Instant::now();
    let mut scope = session.refresh(&options, Some(&ledger), false)?;
    let elapsed = started.elapsed();
    let budget = std::time::Duration::from_secs(180);
    let state = py.decode(&session.refresh.attr("state")?)?;
    if state == "failed" {
        let mut reply = py.scan_failure(&session.refresh, &failure)?;
        reply["within_budget"] = json!(false);
        return Ok(reply);
    }
    if state != "ready" || (!request.full && elapsed >= budget) {
        return Err(format!(
            "merge index refresh ended {state} after {:.3} seconds",
            elapsed.as_secs_f64()
        ));
    }
    if let Some(scope) = &mut scope {
        scope.retain_ready(&session)?;
    }
    let mut apply_attempted = false;
    let report = pages(&session, scope.as_ref(), &request, &mut apply_attempted);
    // Individual transactions can commit before a later page or cursor settlement fails.
    if apply_attempted {
        if let Err(error) = publish_snapshot(&session) {
            eprintln!("keeper: merge close snapshot publication failed: {error}");
        }
    }
    let report = report?;
    if request.apply {
        let bundle = session.refresh.attr("_bundle")?;
        if let Some(scope) = scope {
            scope.verify(&session)?;
            scope.settle_applied(&ledger, &settings.cursor_state, &report.closed)?;
        } else {
            let proven_pending = report
                .deployments
                .iter()
                .filter_map(|row| row["key"].as_str())
                .chain(report.parts.iter().filter_map(|row| row["key"].as_str()))
                .map(str::to_owned)
                .collect();
            scope::settle_full(
                &session,
                &bundle,
                &ledger,
                &settings.cursor_state,
                &report.pending,
                &proven_pending,
            )?;
        }
    }
    let mut response = json!({
        "scan": "ready", "elapsed_seconds": elapsed.as_secs_f64(), "within_budget": elapsed < budget,
        "budget_seconds": (!request.full).then_some(budget.as_secs()),
        "closed": report.closed, "listed": report.listed, "would_close": report.would_close,
        "scan_errors": report.errors, "deployment_pending": report.deployments,
        "parts": report.parts, "merged_not_done": report.pending.len(),
    });
    if !request.apply {
        super::report::attach_dispositions(&session, &mut response)?;
    }
    Ok(response)
}

fn lock_pass(path: &Path) -> Result<lockfile::LockGuard> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    record_io::ensure_private_dir(parent)
        .map_err(|error| format!("create cursor directory: {error}"))?;
    let name = path
        .file_name()
        .ok_or("invalid cursor path")?
        .to_string_lossy();
    lockfile::try_lock(&parent.join(format!("{name}.pass.lock")))
        .map_err(|error| format!("lock merge close pass: {error}"))?
        .ok_or_else(|| "merge close pass already running".into())
}

#[derive(Default)]
struct Pages {
    closed: BTreeSet<String>,
    pending: BTreeSet<String>,
    listed: Vec<Value>,
    would_close: Vec<Value>,
    deployments: Vec<Value>,
    parts: Vec<Value>,
    errors: BTreeMap<String, Value>,
}

/// Keep each authoritative applying page under the daemon's ordinary writer lock.
fn pages(
    session: &Session<'_>,
    scope: Option<&scope::Selection>,
    request: &Request,
    apply_attempted: &mut bool,
) -> Result<Pages> {
    let py = session.py;
    let apply = request.apply;
    let seats = py.json(&request.require_seats)?;
    let yes = py.module("builtins")?.attr("True")?;
    let bundle = session.refresh.attr("_bundle")?;
    let principal = if apply {
        session.server.attr("system")?
    } else {
        py.module("plangraph.keeper.auth")?.method(
            "Principal",
            &[
                &py.text("system")?,
                &py.text("system")?,
                &py.module("builtins")?.method("list", &[])?,
                &session.none,
            ],
        )?
    };
    let mut pages = Pages::default();
    let mut after = None::<String>;
    loop {
        let cursor = after.as_deref().map(|key| py.text(key)).transpose()?;
        let cursor = cursor.as_ref().unwrap_or(&session.none);
        let timing = py.module("plangraph.keeper.timing")?;
        let budget = timing.method("io_budget", &[&py.int(90)?])?;
        let page = py.with(&budget, |_| {
            if apply {
                let lock = timing.method(
                    "lock_scope",
                    &[&session.server.attr("lock")?, &py.text("merge_close")?],
                )?;
                py.with(&lock, |_| {
                    *apply_attempted = true;
                    apply_page(session, scope, &principal, &bundle, cursor, &yes, &seats)
                })
            } else {
                session.preview_page(
                    &principal,
                    &session.none,
                    &bundle,
                    &py.int(scope::PAGE_SIZE as _)?,
                    cursor,
                    &yes,
                    scope,
                    &seats,
                )
            }
        })?;
        let page: Value = page.decode_json()?;
        pages.add(&page)?;
        let Some(next) = page["next_after"].as_str() else {
            if !page["next_after"].is_null() {
                return Err("Keeper returned an invalid close cursor".into());
            }
            return Ok(pages);
        };
        if next.is_empty() || after.as_deref().is_some_and(|prior| prior >= next) {
            return Err("Keeper close cursor did not advance".into());
        }
        after = Some(next.to_owned());
    }
}

fn apply_page<'py>(
    session: &Session<'py>,
    scope: Option<&scope::Selection>,
    principal: &Object<'py>,
    bundle: &Object<'py>,
    after: &Object<'py>,
    yes: &Object<'py>,
    seats: &Object<'py>,
) -> Result<Object<'py>> {
    let py = session.py;
    let store = session.server.attr("store")?;
    let fields = store.attr("__dict__")?;
    let saved = fields.method("copy", &[])?;
    let names: Vec<String> = py
        .module("builtins")?
        .method("list", &[&bundle.method("keys", &[])?])?
        .decode_json()?;
    fields.method("update", &[bundle])?;
    let result = (|| {
        if let Some(scope) = scope {
            scope.bind_page(session, &store, &session.none, after)?;
        }
        super::release::with_gate(py, &store, || {
            store.attr("close_merged_auto")?.call(
                &[principal],
                &[
                    ("apply", yes),
                    ("frozen", yes),
                    ("limit", &py.int(scope::PAGE_SIZE as _)?),
                    ("after", after),
                    ("require_seats", seats),
                ],
            )
        })
    })();
    for name in names
        .iter()
        .map(String::as_str)
        .chain(["_auto_merge_candidates"])
    {
        let key = py.text(name)?;
        if saved.method("__contains__", &[&key])?.truth()? {
            fields.method(
                "__setitem__",
                &[&key, &saved.method("__getitem__", &[&key])?],
            )?;
        } else {
            fields.method("pop", &[&key, &session.none])?;
        }
    }
    if result.is_err() && store.attr("conn")?.attr("lost")?.truth()? {
        session
            .server
            .method("fail", &[&py.text("postgres connection lost")?])?;
    }
    result
}

/// The configured snapshot captures through a separate committed reader.
fn publish_snapshot(session: &Session<'_>) -> Result<()> {
    let server = &session.server;
    let writer = server.attr("snapshot_writer")?;
    if writer.truth()? {
        writer.method("mark", &[])?;
    } else {
        session
            .py
            .module("plangraph.keeper.api")?
            .method("write_snapshot", &[server, &server.attr("system")?])?;
    }
    Ok(())
}

impl Pages {
    fn add(&mut self, page: &Value) -> Result<()> {
        let rows = |field: &str| {
            page[field]
                .as_array()
                .ok_or_else(|| format!("Keeper close reply omitted {field}"))
        };
        for row in rows("closed")? {
            let key = row["key"]
                .as_str()
                .ok_or("Keeper close reply omitted a key")?;
            self.closed.insert(key.to_owned());
            self.pending.remove(key);
        }
        for field in ["listed", "deployment_pending", "parts", "would_close"] {
            for row in rows(field)? {
                let key = row["key"]
                    .as_str()
                    .ok_or("Keeper close reply omitted a key")?;
                if !self.closed.contains(key) {
                    self.pending.insert(key.to_owned());
                }
            }
        }
        self.listed.extend_from_slice(rows("listed")?);
        self.deployments
            .extend_from_slice(rows("deployment_pending")?);
        self.parts.extend_from_slice(rows("parts")?);
        self.would_close.extend_from_slice(rows("would_close")?);
        if let Some(errors) = page["scan_errors"].as_object() {
            self.errors.extend(errors.clone());
        }
        Ok(())
    }
}
