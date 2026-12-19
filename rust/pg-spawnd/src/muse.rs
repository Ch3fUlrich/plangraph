//! Native Muse Code CLI route and launch adapter.
use crate::{
    errors::{RefusalKind, ToolError},
    launch::LaunchSpec,
    placement::parameter,
};

#[path = "muse_route.rs"]
mod route;
pub(crate) use route::{dispatch_seats, extend_route, pinned};

/// Apply the planner's configured harness pause before adding a native Muse leg.
pub(crate) fn role_allowed(role: &str) -> bool {
    let policy = std::env::var_os("PLANGRAPH_ROUTE_POLICY")
        .filter(|path| !path.is_empty())
        .map_or_else(
            || Ok(include_str!("../../../src/plangraph/planner/route_policy.json").to_owned()),
            std::fs::read_to_string,
        );
    policy
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .is_some_and(|policy| {
            let Some(pause) = policy["paused_harnesses"].get("muse") else {
                return true;
            };
            pause["allowed_roles"]
                .as_array()
                .is_some_and(|roles| roles.iter().any(|item| item == role))
        })
}
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::LazyLock,
    time::{Duration, Instant},
};

static LEG: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../muse-leg.json")).expect("valid Muse route registry")
});

/// The installed CLI leg for both supported roles.
pub(crate) fn leg() -> &'static Value {
    &LEG
}

/// Identify a Muse CLI launch independently of its provider and model.
pub(crate) fn is_muse(leg: &Value) -> bool {
    leg["harness"] == "muse"
}

/// Select a real temp root outside the canonical worktree, including symlinked roots.
fn temp_root(cwd: &Path) -> Result<PathBuf, ToolError> {
    temp_root_from(
        cwd,
        [
            Some(std::env::temp_dir()),
            std::env::var_os("HOME").map(PathBuf::from),
            std::env::var_os("USERPROFILE").map(PathBuf::from),
        ]
        .into_iter()
        .flatten(),
    )
}

/// Resolve candidate directories and select the first one outside the checkout.
fn temp_root_from(
    cwd: &Path,
    candidates: impl IntoIterator<Item = PathBuf>,
) -> Result<PathBuf, ToolError> {
    let canonical = cwd
        .canonicalize()
        .map_err(|_| parameter("Muse checkout unavailable"))?;
    candidates
        .into_iter()
        .filter_map(|path| path.canonicalize().ok())
        .find(|path| path.is_dir() && !path.starts_with(&canonical))
        .ok_or_else(|| parameter("Muse requires a temporary directory outside the checkout"))
}

/// Construct the headless invocation on the worker that will start it.
pub(crate) fn launch(
    state: &Path,
    request: &Value,
    executable: PathBuf,
) -> Result<LaunchSpec, ToolError> {
    let checkout = request["cwd"]
        .as_str()
        .map(Path::new)
        .ok_or_else(|| parameter("Muse checkout required"))?;
    let run = request["run_id"]
        .as_str()
        .ok_or_else(|| parameter("invalid Muse run id"))?;
    let prompt_file = pg_worker_core::run::record::run_dir(state, run)
        .map_err(|_| parameter("invalid Muse run id"))?
        .join("prompt.txt");
    let prompt_file =
        std::path::absolute(prompt_file).map_err(|_| parameter("Muse prompt path unavailable"))?;
    let candidate = &request["leg"];
    let mut argv = vec![executable.to_string_lossy().into_owned(), "exec".into()];
    for (flag, value) in [
        ("--model", &candidate["model"]),
        ("--reasoning-effort", &candidate["effort"]),
    ] {
        argv.extend([
            flag.into(),
            value
                .as_str()
                .ok_or_else(|| parameter("incomplete Muse leg"))?
                .into(),
        ]);
    }
    argv.extend([
        "--prompt-file".into(),
        prompt_file.to_string_lossy().into_owned(),
        "--json".into(),
        "--disable-reminders".into(),
        "--disable-request-user-input".into(),
        "--no-session-log".into(),
    ]);
    if let Some(provider) = candidate["provider"].as_str() {
        argv.extend(["--provider".into(), provider.into()]);
    }
    if let Some(base_url) = candidate["base_url"].as_str() {
        argv.extend(["--base-url".into(), base_url.into()]);
    }
    if request["role"] == "review" {
        argv.extend([
            "--disable-write".into(),
            "--approval-mode".into(),
            "never".into(),
        ]);
    }
    let tmp = temp_root(checkout)?.to_string_lossy().into_owned();
    let review = request["role"] == "review";
    let mut env: std::collections::BTreeMap<String, String> = std::env::vars_os()
        .filter_map(|(key, val)| Some((key.into_string().ok()?, val.into_string().ok()?)))
        .filter(|(key, _)| !review || review_env(key))
        .collect();
    for name in ["TMPDIR", "TEMP", "TMP"] {
        env.retain(|key, _| !key.eq_ignore_ascii_case(name));
        env.insert(name.into(), tmp.clone());
    }
    let prompt = request["prompt"]
        .as_str()
        .ok_or_else(|| parameter("Muse prompt required"))?
        .to_owned();
    Ok(LaunchSpec {
        argv,
        cwd: checkout.into(),
        env,
        stdin: Some(prompt.clone()),
        prompt: Some(prompt),
        warnings: None,
        events: None,
        max_request_tokens: candidate["max_request_tokens"].as_u64(),
        split_inline_diff: false,
    })
}

/// Keep repository tools and Muse authentication available without forwarding unrelated keys.
fn review_env(name: &str) -> bool {
    matches!(
        name.to_ascii_uppercase().as_str(),
        "PATH"
            | "HOME"
            | "USERPROFILE"
            | "APPDATA"
            | "LOCALAPPDATA"
            | "SYSTEMROOT"
            | "COMSPEC"
            | "PATHEXT"
            | "XDG_CACHE_HOME"
            | "XDG_CONFIG_HOME"
            | "XDG_DATA_HOME"
            | "XDG_STATE_HOME"
            | "LANG"
            | "LC_ALL"
            | "TERM"
            | "META_API_KEY"
            | "MUSE_API_KEY"
            | "CARGO_TARGET_DIR"
            | "CARGO_BUILD_BUILD_DIR"
            | "CARGO_HOME"
            | "CARGO_INCREMENTAL"
            | "RUSTUP_HOME"
            | "RUSTC_WRAPPER"
            | "SCCACHE_DIR"
            | "SCCACHE_CACHE_SIZE"
            | "SCCACHE_ALLOW_INCREMENTAL"
            | "SSL_CERT_FILE"
            | "SSL_CERT_DIR"
            | "HTTP_PROXY"
            | "HTTPS_PROXY"
            | "NO_PROXY"
    )
}

pub(crate) use pg_worker_core::muse::executable;

/// Probe the supplied executable using the regular Muse launch transport.
pub(crate) fn probe_executable(executable: Option<PathBuf>, timeout: Duration) -> Value {
    let start = Instant::now();
    let outcome = (|| {
        let executable = executable.ok_or("client_missing")?;
        let state = tempfile::tempdir().map_err(|_| "probe_directory_unavailable")?;
        let run = pg_worker_core::run::record::new_run_id();
        let cwd = std::env::current_dir().map_err(|_| "probe_checkout_unavailable")?;
        let request = json!({"role":"review","run_id":run,"cwd":cwd,"leg":leg(),"prompt":"Reply with only MUSE_PROBE_OK. Use no tools."});
        let mut launch =
            launch(state.path(), &request, executable).map_err(|_| "launch_refused")?;
        launch.argv.push("--disable-shell".into());
        crate::runs::store_prompt(
            state.path(),
            &run,
            &mut launch,
            &mut json!({}),
            false,
            &Default::default(),
        )
        .map_err(|_| "prompt_unavailable")?;
        let mut command = Command::new(&launch.argv[0]);
        command
            .args(&launch.argv[1..])
            .current_dir(&launch.cwd)
            .env_clear()
            .envs(&launch.env);
        let (code, stdout, stderr) = crate::adapter::run_command(command, timeout)
            .map_err(|_| "probe_failed_or_timed_out")?;
        let stdout = String::from_utf8_lossy(&stdout);
        if code == 0
            && pg_worker_core::muse::answer(&stdout)
                .is_some_and(|answer| answer.trim() == "MUSE_PROBE_OK")
        {
            Ok(())
        } else {
            Err(pg_worker_core::muse::refusal(&stdout, &stderr).unwrap_or("no_probe_answer"))
        }
    })();
    json!({"id":LEG["id"],"model":LEG["model"],"harness":"muse","ok":outcome.is_ok(),
        "reason":outcome.err().unwrap_or("served"),"seconds":start.elapsed().as_secs_f64()})
}

/// Report a missing CLI as a launch refusal.
pub(crate) fn missing() -> ToolError {
    ToolError::Refused {
        kind: RefusalKind::Spawn,
        message: "Muse client_missing: muse is not on PATH".into(),
        legs: vec![],
    }
}

#[cfg(test)]
#[path = "muse_tests.rs"]
mod tests;
