//! Bind the binary's batch command to an admitted native run under its supervisor lock.
use super::{
    batch_services::Services, batch_steps_actions::Actions, commands, output, Driver, Host,
};
use pg_spawnd::batch_steps_cli::{self, Admitted, Args};
use pg_worker_core::run::record::{run_dir, valid_run_id};
use serde_json::{json, Value};
use std::{io::Write, path::Path, process::Command};

pub(crate) fn execute(argv: &[String], out: &mut dyn Write) -> Result<(), String> {
    let result = batch_steps_cli::dispatch_native(
        argv,
        crate::round_progress::MAX_ROUNDS,
        admit,
        out,
        &mut || chrono::Utc::now().timestamp_millis(),
    );
    match result {
        Ok(0) => Ok(()),
        Ok(code) => std::process::exit(code),
        Err(error) if error.exit_code() == 2 => Err(error.to_string()),
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(error.exit_code())
        }
    }
}

pub(super) fn check_legacy(record: &Value) -> Result<(), String> {
    if record["batch_steps_file"].is_string() {
        return Err("run is bound to batch-steps; use that command to resume".into());
    }
    Ok(())
}

pub(super) fn refuse_legacy(path: &Path) -> Result<(), String> {
    use pg_spawnd::record_file::{read_json, ReadError};
    match read_json(path) {
        Ok(record) => check_legacy(&record),
        Err(ReadError::Missing) => Ok(()),
        Err(ReadError::Invalid) => Err("cannot validate the existing native run record".into()),
    }
}

fn text<'a>(value: &'a Value, field: &str) -> Result<&'a str, String> {
    value[field]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("native batch request missing {field}"))
}

fn validate_identity(
    request: &Value,
    record: &Value,
    id: &str,
    args: &Args,
    path: &Path,
) -> Result<(), String> {
    let card = &request["card"];
    let admitted = &request["record"];
    if request["record_path"] != json!(path)
        || record["run_id"] != id
        || admitted["run_id"] != id
        || record["run_kind"] != "native-codex"
        || admitted["run_kind"] != "native-codex"
        || record["overflow_remote"] == true
        || record["origin_receipt"] == true
        || record["repo"] != json!(args.repo)
        || admitted["repo"] != record["repo"]
        || admitted["host"] != record["host"]
        || admitted["tool_path"] != record["tool_path"]
        || admitted["base_ref"] != record["base_ref"]
        || card["base_ref"] != record["base_ref"]
        || card["lane_admitted"] != true
        || card["item_keys"] != json!(args.items)
    {
        return Err("native request, run record, and ordered admission do not match".into());
    }
    let host = text(record, "host")?;
    let tools = text(record, "tool_path")?;
    if std::env::var("PLANGRAPH_HOST_NAME").as_deref() != Ok(host)
        || std::env::var("PATH").as_deref() != Ok(tools)
    {
        return Err("batch-steps requires the admitted local host and tool PATH".into());
    }
    match record["batch_steps_file"].as_str() {
        Some(pinned) if Path::new(pinned) == args.steps => Ok(()),
        Some(_) => Err("native run is bound to a different steps file".into()),
        None if record["status"] == "running"
            && record["pid"].is_null()
            && record["session_id"].is_null()
            && record["ended"].is_null() =>
        {
            Ok(())
        }
        None => Err("native run has already started outside batch-steps".into()),
    }
}

fn admit(args: &Args) -> Result<(Admitted, Actions), String> {
    let state = pg_spawnd::state::resolve_state(None, |key| std::env::var_os(key))?;
    let outside = "request is outside the configured native run directory";
    let state = state.canonicalize().map_err(|_| outside)?;
    let directory = args.request.parent().ok_or(outside)?;
    let id = directory
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|id| valid_run_id(id))
        .ok_or(outside)?;
    let expected = run_dir(&state, id).map_err(|_| outside)?;
    if expected != directory
        || directory.canonicalize().ok().as_deref() != Some(directory)
        || args.request != expected.join("native-request.json")
    {
        return Err(outside.into());
    }
    let path = directory.join("record.json");
    let mut owner = crate::writer_control::supervisor_guard(&path)?;
    let request = commands::read_record(&args.request)?;
    let mut record = commands::read_record(&path)?;
    if let Some(reason) = record["gitconfig_gate_failure"].as_str() {
        return Err(reason.to_owned());
    }
    if record["batch_steps_file"].is_null() {
        crate::writer_control::require_clear_recovery(&record)?;
    }
    validate_identity(&request, &record, id, args, &path)?;

    let card = &request["card"];
    let pins = &card["batch_steps"];
    if pins["base"] != args.base
        || pins["batch_key"] != args.batch_key
        || pins["ci_class_command"] != json!(args.ci_class_command)
        || pins["train_join_command"] != json!(args.train_join_command)
    {
        return Err("batch base, key, or provider differs from the admitted card".into());
    }
    // Any restart of a bound run skips the provider check, not only a terminal replay: the
    // card's pins are kept so a decommissioned provider cannot stop the saved run from being
    // re-reported. A provider that disappears mid-run then surfaces at `ci_class` or
    // `train_join`, not at admission.
    let resume = record["batch_steps_file"].is_string();
    require_providers(
        [
            args.ci_class_command.as_path(),
            args.train_join_command.as_path(),
        ],
        resume,
    )?;
    let lane = text(card, "push_ref")?;
    let branch = lane
        .strip_prefix("refs/heads/lane/")
        .filter(|name| !name.is_empty())
        .ok_or("batch requires an admitted lane push ref")?;
    let tools = text(&record, "tool_path")?.to_owned();
    let host_name = text(&record, "host")?.to_owned();
    let git = |argv: &[&str]| {
        output(
            Command::new("git")
                .current_dir(&args.repo)
                .env("PATH", &tools)
                .args(argv),
        )
    };
    git(&["check-ref-format", lane])?;
    let base = git(&[
        "rev-parse",
        "--verify",
        &format!("{}^{{commit}}", args.base),
    ])?;
    if base != args.base {
        return Err("batch base is not an exact local commit".into());
    }
    let origin = git(&["remote", "get-url", "origin"])?;
    let destination = pg_worker_core::lane_repo::destination(&args.repo, "origin")?;
    let repo = text(pins, "repo")?.to_ascii_lowercase();
    if destination.host.is_empty()
        || destination.path != repo
        || repo.split('/').count() != 2
        || pins["origin"] != origin
        || std::env::var("GH_REPO").is_ok_and(|value| !value.is_empty())
        || std::env::var("GH_HOST")
            .is_ok_and(|value| !value.is_empty() && value != destination.host)
    {
        return Err(
            "native batch origin or tool repository differs from the admitted repository".into(),
        );
    }
    let worktree = if resume {
        Path::new(text(&record, "cwd")?).to_path_buf()
    } else {
        pg_worker_core::work_disks::repository_directory(
            &args.repo,
            pg_worker_core::work_disks::CheckoutKind::Runs,
        )
        .map_err(|error| error.to_string())?
        .map_or_else(|| directory.join("worktree"), |root| root.join(id))
    };
    let placement = commands::cargo_admission(
        if resume {
            record.get("cargo_build")
        } else {
            request.get("cargo_build")
        },
        resume,
        &record,
    )?;
    record["cargo_build"] = json!(placement);
    owner.bind_worktree(&worktree)?;
    record["cwd"] = json!(worktree);
    record["review_dir"] = json!(directory.join("reviews"));
    pg_spawnd::lane_guard::publish_marker(&request, &mut record);
    let mut host = Host::from_request(&request, &record, path)?;
    if !resume {
        record
            .as_object_mut()
            .expect("native batch record")
            .remove("review_python");
    }
    host.configure_for_run(&request, &mut record)?;
    if !resume && record["round_cause"].is_null() {
        let admission = crate::native_writer::rounds::admit(&state, &request, &mut record)?;
        host.save(&record)?;
        drop(admission);
    }
    let adoption = request
        .get("batch_claims")
        .map(|value| serde_json::from_value(value.clone()))
        .transpose()
        .map_err(|_| "invalid adopted batch epochs")?;
    let services = Services {
        repo: repo.clone(),
        batch: args.batch_key.clone(),
        base: base.clone(),
        run_id: id.into(),
        repo_dir: args.repo.clone(),
        tool_path: tools,
        claim_path: directory.join("batch-steps-claim.json"),
        ci: args.ci_class_command.clone(),
        train: args.train_join_command.clone(),
        adoption,
    };
    let (owner, checkout) = owner.into_locks();
    let mut actions = Actions::new(host, record, services, args, format!("lane/{branch}"));
    actions._checkout_owner = checkout;
    Ok((
        Admitted {
            repo_slug: repo,
            origin,
            run_id: id.into(),
            host: host_name,
            lane: lane.into(),
            worktree,
            items: args.items.clone(),
            base,
            journal: true,
            _owner: owner,
        },
        actions,
    ))
}

/// A fresh run needs canonical provider executables; every restart (`resume`) keeps the card's
/// pins even after a provider was decommissioned. Such a missing provider is reported when its
/// step runs, not at admission.
fn require_providers(providers: [&Path; 2], resume: bool) -> Result<(), String> {
    if resume {
        return Ok(());
    }
    for provider in providers {
        if provider.canonicalize().ok().as_deref() != Some(provider) {
            return Err("batch providers must be canonical executables".into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::require_providers;
    use std::fs;

    #[test]
    fn terminal_replay_tolerates_a_decommissioned_provider() {
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join("provider");
        fs::write(&live, "").unwrap();
        let missing = dir.path().join("decommissioned");
        assert!(require_providers([live.as_path(), live.as_path()], false).is_ok());
        let gone = [missing.as_path(), missing.as_path()];
        assert!(require_providers(gone, false)
            .unwrap_err()
            .contains("canonical executables"));
        assert!(require_providers(gone, true).is_ok());
    }
}
