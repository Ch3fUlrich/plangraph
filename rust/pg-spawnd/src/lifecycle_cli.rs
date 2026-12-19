use pg_spawnd::record_file::{read_json, ReadError};
use pg_worker_core::run::{lifecycle, record, record_io::atomic_write_private};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::{Read, Write},
    path::Path,
};

/// Follow saved completed runs until the leaf, refusing a repeated run ID.
fn follow_child(state: &Path, id: &str) -> Result<String, String> {
    let mut current = id.to_owned();
    let mut seen = HashSet::new();
    while seen.insert(current.clone()) {
        let path = record::run_dir(state, &current).map_err(|error| error.to_string())?;
        let row = crate::records::read_record_file(&path.join("record.json"))
            .map_err(|error| error.into_error_data().message.into_owned())?;
        if row["status"] != "completed"
            || row["child_run_id"].is_null()
            || row["child_run_id"] == ""
        {
            return Ok(current);
        }
        current = row["child_run_id"]
            .as_str()
            .filter(|child| record::valid_run_id(child))
            .ok_or("invalid writer continuation run id")?
            .to_owned();
    }
    Err(format!("cyclic writer continuation at {current}"))
}

const LIFECYCLE_USAGE: &str = concat!(
    "usage: pg-spawnd runs --changed-since CURSOR | runs --follow-child RUN_ID",
    " | record-publish [--cancellation-projection] | record-recover",
    " | reconcile-supervisors [RUN_ID|--probe]"
);

const REPLAY_USAGE: &str = "usage: PLANGRAPH_B16_BUNDLE=BUNDLE pg-spawnd replay-b16 OUTPUT.tsv";

/// Read one side of a bundle pair and validate the identity and TSV status field.
fn bundle_record(path: &Path, side: &str, id: &str) -> Result<Option<Value>, String> {
    match read_json(path) {
        Ok(row) if row["run_id"] == id && replay_state(&row).is_some() => Ok(Some(row)),
        Err(ReadError::Missing) => Ok(None),
        _ => Err(format!("invalid B16 {side} record for {id}")),
    }
}

/// Read a status that can occupy a single TSV field.
fn replay_state(row: &Value) -> Option<&str> {
    row["status"]
        .as_str()
        .filter(|status| !status.is_empty() && !status.contains(['\t', '\r', '\n']))
}

/// Project captured pairs using an isolated owner journal and write a state-only report.
fn replay_b16(bundle: &Path, report: &Path, out: &mut dyn Write) -> Result<(), String> {
    let owner_runs = bundle.join("owner/runs");
    let owner_state =
        tempfile::tempdir().map_err(|error| format!("B16 temporary journal: {error}"))?;
    let entries = fs::read_dir(bundle.join("dispatcher"))
        .map_err(|error| format!("B16 dispatcher directory: {error}"))?;
    let mut pairs = BTreeMap::new();
    for entry in entries {
        let entry = entry.map_err(|error| format!("B16 dispatcher entry: {error}"))?;
        let name = entry.file_name();
        let Some(id) = name.to_str().filter(|id| record::valid_run_id(id)) else {
            continue;
        };
        let Some(owner) = bundle_record(&owner_runs.join(id).join("record.json"), "owner", id)?
        else {
            continue;
        };
        let Some(dispatcher) = bundle_record(&entry.path().join("record.json"), "dispatcher", id)?
        else {
            continue;
        };
        let path = record::run_dir(owner_state.path(), id)
            .map_err(|error| error.to_string())?
            .join("record.json");
        lifecycle::publish(owner_state.path(), &path, &owner)
            .map_err(|error| format!("B16 owner journal for {id}: {error}"))?;
        let status = replay_state(&owner).expect("validated B16 owner state");
        pairs.insert(id.to_owned(), (status.to_owned(), dispatcher));
    }
    let project = crate::run_owner_client::View::replay_journal(owner_state.path())
        .map_err(|error| format!("B16 dispatcher projection: {error}"))?;
    let mut tsv = b"run_id\towner_state\tdispatcher_state\n".to_vec();
    let total = pairs.len();
    let mut terminal = 0;
    let mut running = 0;
    for (id, (owner, dispatcher)) in pairs {
        let dispatcher = project(dispatcher);
        terminal += usize::from(crate::run_owner_client::settled(&dispatcher));
        running += usize::from(dispatcher["status"] == "running");
        writeln!(
            tsv,
            "{id}\t{owner}\t{}",
            replay_state(&dispatcher).expect("projected B16 dispatcher state"),
        )
        .map_err(|error| error.to_string())?;
    }
    atomic_write_private(report, &tsv).map_err(|error| format!("B16 report: {error}"))?;
    writeln!(
        out,
        "B16 replay: {terminal} of {total} pairs terminal on the dispatcher side, {running} left running"
    )
    .map_err(|error| error.to_string())
}

/// Run or skip the offline replay before resolving live spawner state.
fn replay_command(args: &[String], out: &mut dyn Write) -> Result<(), String> {
    if matches!(args, [flag] if flag == "--help" || flag == "-h") {
        return writeln!(out, "{REPLAY_USAGE}").map_err(|error| error.to_string());
    }
    let Some(bundle) = std::env::var_os("PLANGRAPH_B16_BUNDLE").filter(|path| !path.is_empty())
    else {
        return writeln!(
            out,
            "B16 replay skipped: PLANGRAPH_B16_BUNDLE is unset or empty"
        )
        .map_err(|error| error.to_string());
    };
    let [report] = args else {
        return Err(REPLAY_USAGE.into());
    };
    replay_b16(Path::new(&bundle), Path::new(report), out)
}

/// Decode one bounded record passed from the compatibility CLI.
fn input_record() -> Result<Value, String> {
    const LIMIT: usize = 16 * 1024 * 1024;
    let mut bytes = Vec::new();
    std::io::stdin()
        .take(LIMIT as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "record input failed")?;
    if bytes.len() > LIMIT {
        return Err("record input too large".into());
    }
    serde_json::from_slice(&bytes).map_err(|_| "invalid record JSON".into())
}

/// Reconcile available evidence and report an inconclusive result for unreadable inputs.
fn reconcile_supervisors(
    state: Option<&Path>,
    args: &[String],
    out: &mut dyn Write,
) -> Result<(), String> {
    let result = match args {
        [] => {
            if let Some(state) = state {
                crate::records::reconcile_supervisors(state);
            }
            Ok(())
        }
        [flag] if flag == "--probe" => {
            let gone = input_record().is_ok_and(|row| crate::records::supervisor_gone(&row));
            writeln!(out, "{gone}")
        }
        [id] if record::valid_run_id(id) => {
            let settled = state
                .and_then(|state| crate::records::read_local_record(state, id).ok())
                .filter(crate::runs::terminal)
                .unwrap_or(Value::Null);
            writeln!(out, "{settled}")
        }
        _ => return Err("usage: pg-spawnd reconcile-supervisors [RUN_ID|--probe]".into()),
    };
    result.map_err(|error| error.to_string())
}

/// Run a lifecycle operation against the host's configured state.
pub(crate) fn execute(verb: &str, args: &[String], out: &mut dyn Write) -> Result<(), String> {
    if verb == "replay-b16" {
        return replay_command(args, out);
    }
    let state = crate::state::resolve_state(None, |name| std::env::var_os(name));
    if verb == "reconcile-supervisors" {
        return reconcile_supervisors(state.ok().as_deref(), args, out);
    }
    let state = state?;
    let result = match (verb, args) {
        ("record-recover", []) => {
            lifecycle::recover(&state).map_err(|error| error.to_string())?;
            #[cfg(target_os = "linux")]
            pg_spawnd::external_run::recover(&state).map_err(|error| error.to_string())?;
            crate::records::reap::reap(&state)
                .map_err(|error| error.into_error_data().message.into_owned())?;
            Ok(())
        }
        ("runs", [flag, cursor]) if flag == "--changed-since" => {
            let cursor = cursor.parse().map_err(|_| "invalid run lifecycle cursor")?;
            crate::records::reconcile_supervisors(&state);
            let page = lifecycle::page(&state, cursor).map_err(|error| error.to_string())?;
            writeln!(out, "{page}")
        }
        ("runs", [flag, id]) if flag == "--follow-child" => {
            writeln!(out, "{}", follow_child(&state, id)?)
        }
        ("record-publish", options)
            if options.is_empty() || options == ["--cancellation-projection"] =>
        {
            let value = input_record()?;
            let id = value["run_id"].as_str().ok_or("missing run id")?;
            let path = record::run_dir(&state, id).map_err(|error| error.to_string())?;
            let path = path.join("record.json");
            if options.is_empty() {
                lifecycle::publish(&state, &path, &value)
            } else {
                lifecycle::publish_cancellation_projection(&path, &value)
            }
        }
        _ => return Err(LIFECYCLE_USAGE.into()),
    };
    result.map_err(|error| error.to_string())
}
