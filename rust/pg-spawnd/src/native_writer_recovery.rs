use pg_worker_core::run::{lifecycle, record::run_dir, record_io::atomic_write_private};
use serde_json::{json, Value};
use std::{
    io::{Read, Write},
    path::Path,
    process::Command,
};

const PATCH: &str = "uncommitted.patch";
const INDEX_PATCH: &str = "uncommitted-index.patch";
const DIFF_FLAGS: &[&str] = &[
    "--no-ext-diff",
    "--no-textconv",
    "--no-renames",
    "--no-color",
];

/// Run Git without interpreting its binary patch as text.
fn git(cwd: &Path, tool_path: &str, args: &[&str]) -> Result<Vec<u8>, String> {
    let mut command = Command::new("git");
    command
        .current_dir(cwd)
        .env("PATH", tool_path)
        .arg("--no-replace-objects")
        .args(args);
    // The owning checkout selects Git metadata; preserve identity and configured hooks.
    for variable in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_NAMESPACE",
    ] {
        command.env_remove(variable);
    }
    let output = command.output().map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(format!(
            "git {}: {}",
            args[0],
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(output.stdout)
}

/// Capture the worktree changes and index separately so staged-only content remains available.
fn patch(cwd: &Path, tool_path: &str, index: bool) -> Result<Vec<u8>, String> {
    let mut args = vec!["diff", "--binary", "--full-index"];
    args.extend(DIFF_FLAGS);
    if index {
        args.push("--cached");
    }
    args.extend(["HEAD", "--"]);
    git(cwd, tool_path, &args)
}

/// Verify a recovery commit against the saved patch and its one expected parent.
fn verify_commit(
    cwd: &Path,
    tools: &str,
    base: &str,
    head: &str,
    message: &str,
    saved: &[u8],
) -> Result<(), String> {
    let ancestry = git(cwd, tools, &["rev-list", "--parents", "-1", head])?;
    let expected = format!("{head} {base}");
    let actual_message = git(cwd, tools, &["log", "-1", "--format=%B", head])?;
    let mut args = vec!["diff", "--binary", "--full-index"];
    args.extend(DIFF_FLAGS);
    args.extend([base, head, "--"]);
    if String::from_utf8_lossy(&ancestry).trim() != expected
        || String::from_utf8_lossy(&actual_message).trim_end() != message
        || git(cwd, tools, &args)? != saved
    {
        return Err("recovery commit does not match the saved edits and writer trailer".into());
    }
    Ok(())
}

/// Save private recovery evidence next to the run record while leaving Git untouched.
pub(super) fn capture(
    cwd: &Path,
    tool_path: &str,
    record_path: &Path,
    base: &str,
) -> Result<Value, String> {
    let path = record_path.with_file_name(PATCH);
    let index_path = record_path.with_file_name(INDEX_PATCH);
    let edits = patch(cwd, tool_path, false)?;
    let index_edits = patch(cwd, tool_path, true)?;
    let mut args = vec!["diff", "--stat=80,60,20"];
    args.extend(DIFF_FLAGS);
    if edits.is_empty() {
        args.push("--cached");
    }
    args.extend(["HEAD", "--"]);
    let stat = git(cwd, tool_path, &args)?;
    atomic_write_private(&path, &edits).map_err(|error| error.to_string())?;
    atomic_write_private(&index_path, &index_edits).map_err(|error| error.to_string())?;
    Ok(json!({
        "base": base, "patch": path, "index_patch": index_path,
        "diffstat": String::from_utf8_lossy(&stat).trim(),
        "command": ["pg-spawnd", "writer-recover", &record_path.to_string_lossy()],
    }))
}

/// Require the local run's own worktree, including an admitted relocated worktree.
fn own_worktree(record_path: &Path, repo: Option<&Path>, cwd: &Path, id: &str) -> bool {
    matches_worktree(
        record_path,
        repo,
        cwd,
        id,
        pg_worker_core::work_disks::configured_roots(),
    )
}

/// Match the admitted per-project run directory irrespective of current placement headroom.
fn matches_worktree(
    record_path: &Path,
    repo: Option<&Path>,
    cwd: &Path,
    id: &str,
    roots: impl Iterator<Item = std::path::PathBuf>,
) -> bool {
    let Ok(cwd) = cwd.canonicalize() else {
        return false;
    };
    let fixed = record_path.with_file_name("worktree");
    use pg_worker_core::work_disks::{self, CheckoutKind};
    let project = repo.and_then(|repo| pg_worker_core::work_copies::project(repo).ok());
    std::iter::once(fixed)
        .chain(roots.filter_map(|root| {
            work_disks::project_root(&root, project.as_deref()?, CheckoutKind::Runs)
                .ok()
                .map(|root| root.join(id))
        }))
        .any(|path| path.canonicalize().is_ok_and(|path| path == cwd))
}

/// Commit only when the failed run still has the captured head, worktree patch and index.
pub(crate) fn execute(args: &[String], out: &mut dyn Write) -> Result<(), String> {
    const USAGE: &str = "usage: pg-spawnd writer-recover RECORD [--discarded]";
    let (path, discarded) = match args {
        [flag] if matches!(flag.as_str(), "--help" | "-h") => {
            return writeln!(out, "{USAGE}").map_err(|error| error.to_string())
        }
        [path] => (path, false),
        [path, flag] if flag == "--discarded" => (path, true),
        _ => return Err(USAGE.into()),
    };
    let path = Path::new(path)
        .canonicalize()
        .map_err(|error| error.to_string())?;
    let state = path
        .ancestors()
        .nth(3)
        .ok_or("invalid recovery record path")?;
    let run = path.parent().ok_or("invalid recovery run directory")?;
    let id = run
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("invalid recovery run id")?;
    if path
        != run_dir(state, id)
            .map_err(|error| error.to_string())?
            .join("record.json")
    {
        return Err("invalid recovery record path".into());
    }
    let _supervisor = crate::writer_control::supervisor_guard(&path)?;
    let _worktree = crate::writer_control::mutation_guard(&path)?;
    let mut record = super::commands::read_record(&path)?;
    if record["run_id"] != id
        || record["status"] != "failed"
        || record["run_kind"] != "native-codex"
        || record["reason"] != "uncommitted_edits"
        || record["recovery_discarded"] == true
        || pg_worker_core::run::review_signal::is_origin_copy(&record)
        || record["survivors"]
            .as_array()
            .is_some_and(|survivors| !survivors.is_empty())
        || record["terminal_error"]
            .as_str()
            .is_some_and(|error| error.starts_with("kill_incomplete:"))
    {
        return Err("recovery requires an owner-local failed native run with pending edits".into());
    }
    let cwd = Path::new(record["cwd"].as_str().ok_or("recovery worktree missing")?);
    if !own_worktree(&path, record["repo"].as_str().map(Path::new), cwd, id) {
        return Err("recovery worktree is outside the run's owned paths".into());
    }
    let tools = record["tool_path"]
        .as_str()
        .ok_or("recovery tool PATH missing")?;
    let head = git(cwd, tools, &["rev-parse", "HEAD"])?;
    let head = String::from_utf8_lossy(&head);
    if let Some(saved) = record["recovered_head"].as_str() {
        return if saved == head.trim() {
            writeln!(out, "{saved}").map_err(|error| error.to_string())
        } else {
            Err("recovered HEAD moved".into())
        };
    }
    if discarded {
        if !git(
            cwd,
            tools,
            &["status", "--porcelain", "--untracked-files=no"],
        )?
        .is_empty()
        {
            return Err("discard acknowledgement requires a clean tracked checkout".into());
        }
        record["recovery_discarded"] = json!(true);
        lifecycle::publish(state, &path, &record).map_err(|error| error.to_string())?;
        return writeln!(out, "discard acknowledged").map_err(|error| error.to_string());
    }
    let base = record["recovery"]["base"]
        .as_str()
        .filter(|sha| pg_worker_core::lane_delete::valid_sha(sha))
        .ok_or("recovery patch base missing")?;
    let mut saved = [Vec::new(), Vec::new()];
    for (number, name) in [PATCH, INDEX_PATCH].into_iter().enumerate() {
        pg_spawnd::record_file::open_record(&path.with_file_name(name))
            .and_then(|mut file| file.read_to_end(&mut saved[number]))
            .map_err(|error| error.to_string())?;
    }
    let index_only = saved[0].is_empty();
    let expected_patch = if index_only { &saved[1] } else { &saved[0] };
    if expected_patch.is_empty() {
        return Err("recovery has no tracked changes to commit".into());
    }
    let effort = super::effort::recorded_effort(record["effort"].as_str());
    let mut message = String::from("Recover uncommitted writer edits\n\n");
    for item in pg_spawnd::lane_guard::record_keys(&record) {
        message.push_str(&format!("Plan-Item: {item}\n"));
    }
    message.push_str(&format!(
        "Writer: codex/{}-{effort} {id}",
        super::WRITER_MODEL
    ));
    if head.trim() == base {
        let worktree = patch(cwd, tools, false)?;
        let already_restored = index_only && &worktree == expected_patch;
        if (saved[0] != worktree && !already_restored) || saved[1] != patch(cwd, tools, true)? {
            return Err("recovery edits changed after the patch was saved".into());
        }
        if index_only {
            if !already_restored {
                git(cwd, tools, &["restore", "--worktree", "--", "."])?;
            }
            if &patch(cwd, tools, false)? != expected_patch {
                return Err("recovery worktree does not match the saved index".into());
            }
            git(cwd, tools, &["commit", "-m", &message])?;
        } else {
            git(cwd, tools, &["commit", "--all", "-m", &message])?;
        }
    }
    if !git(
        cwd,
        tools,
        &["status", "--porcelain", "--untracked-files=no"],
    )?
    .is_empty()
    {
        return Err("recovery HEAD and tracked edits changed after the patch was saved".into());
    }
    let committed = git(cwd, tools, &["rev-parse", "HEAD"])?;
    let new_head = String::from_utf8_lossy(&committed);
    verify_commit(cwd, tools, base, new_head.trim(), &message, expected_patch)?;
    record["recovered_head"] = json!(new_head.trim());
    record["final_head"] = record["recovered_head"].clone();
    if record["writer_fix_round"]["status"] == "running" {
        record["writer_fix_round"]["status"] = json!("recovered");
        record["writer_fix_round"]["head"] = record["recovered_head"].clone();
    }
    lifecycle::publish(state, &path, &record).map_err(|error| error.to_string())?;
    writeln!(out, "{}", record["recovered_head"].as_str().unwrap())
        .map_err(|error| error.to_string())
}

/// Recovery recognizes the same per-project directory used for admission.
#[test]
fn alpha_regression_recovers_a_relocated_run() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("relocated");
    let repo = fixture.path().join("project");
    std::fs::create_dir(&repo).unwrap();
    let cwd = root.join("project/runs/run-fixture");
    std::fs::create_dir_all(&cwd).unwrap();
    let record = fixture.path().join("runs/run-fixture/record.json");
    assert!(matches_worktree(
        &record,
        Some(&repo),
        &cwd,
        "run-fixture",
        [root.clone()].into_iter()
    ));
    assert!(!matches_worktree(
        &record,
        Some(&repo),
        &cwd,
        "run-other",
        [root].into_iter()
    ));
}
