//! CLI handlers and telemetry output for speculative train commands (`TRAIN-SPECULATIVE-NEXT`).
use super::speculative::{
    evaluate_speculative_land, load_predecessor, LandDecision, PrState, PredecessorPrStatus,
};
use super::train::Predecessor;
use chrono::Utc;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

const SPECULATIVE_TELEMETRY_FILE: &str = "speculative-trains.jsonl";

#[derive(Deserialize)]
struct SpeculativeManifestFile {
    name: Option<String>,
    build: Option<String>,
    head: Option<String>,
    train_sha: Option<String>,
    predecessor: Option<Predecessor>,
}

/// Default telemetry directory (`$PLANGRAPH_TELEMETRY_DIR`, `$XDG_DATA_HOME/plangraph/telemetry`,
/// or `$HOME/.local/share/plangraph/telemetry`).
pub fn default_telemetry_dir(home: &Path) -> PathBuf {
    if let Some(dir) = std::env::var_os("PLANGRAPH_TELEMETRY_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir);
    }
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(xdg).join("plangraph/telemetry");
    }
    home.join(".local/share/plangraph/telemetry")
}

/// Appends one JSONL telemetry record to `speculative-trains.jsonl` when `dir` is provided.
pub(super) fn append_telemetry(dir: Option<&Path>, record: &Value) -> Result<(), String> {
    let Some(dir) = dir else {
        return Ok(());
    };
    std::fs::create_dir_all(dir).map_err(|e| format!("telemetry dir {}: {e}", dir.display()))?;
    let path = dir.join(SPECULATIVE_TELEMETRY_FILE);
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("telemetry file {}: {e}", path.display()))?;
    let mut bytes = serde_json::to_vec(record).map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    file.write_all(&bytes)
        .map_err(|e| format!("telemetry write {}: {e}", path.display()))
}

/// Emits one telemetry line and JSONL record when a speculative build branches from `pred`.
pub(super) fn emit_build_telemetry(
    dir: Option<&Path>,
    train_name: &str,
    pred: &Predecessor,
) -> Result<(), String> {
    let record = json!({
        "timestamp": Utc::now().to_rfc3339(),
        "phase": "build",
        "train": train_name,
        "predecessor_name": pred.name,
        "predecessor_head": pred.head,
        "predecessor_pr": pred.pr,
        "decision": "build_on",
        "reason": "predecessor_head",
    });
    append_telemetry(dir, &record)?;
    eprintln!(
        "telemetry: speculative phase=build train={train_name} predecessor={}#{} head={} decision=build_on",
        pred.name, pred.pr, pred.head
    );
    Ok(())
}

/// Fields recorded for one speculative land admission decision.
pub(super) struct LandTelemetry<'a> {
    pub train_name: &'a str,
    pub candidate_head: Option<&'a str>,
    pub pred: &'a Predecessor,
    pub pr_status: &'a PredecessorPrStatus,
    pub main_tip: &'a str,
    pub main_tree: Option<&'a str>,
    pub pred_tree: Option<&'a str>,
    pub decision: &'a LandDecision,
}

/// Emits one telemetry line and JSONL record for a speculative land admission decision.
pub(super) fn emit_land_telemetry(
    dir: Option<&Path>,
    event: &LandTelemetry<'_>,
) -> Result<(), String> {
    let (decision_word, reason_code) = match event.decision {
        LandDecision::Refuse { code, .. } => ("refuse", *code),
        LandDecision::Accept { .. } => ("accept", "tree_equal"),
        LandDecision::Discard { code, .. } => ("discard", *code),
    };
    let record = json!({
        "timestamp": Utc::now().to_rfc3339(),
        "phase": "land",
        "train": event.train_name,
        "head": event.candidate_head,
        "predecessor_name": event.pred.name,
        "predecessor_head": event.pred.head,
        "predecessor_pr": event.pred.pr,
        "main_tip": event.main_tip,
        "merge_commit": event.pr_status.merge_commit,
        "main_tree": event.main_tree,
        "predecessor_tree": event.pred_tree,
        "decision": decision_word,
        "reason": reason_code,
    });
    append_telemetry(dir, &record)?;
    eprintln!(
        "telemetry: speculative phase=land train={} predecessor={}#{} decision={decision_word} reason={reason_code} main_tip={}",
        event.train_name, event.pred.name, event.pred.pr, event.main_tip
    );
    Ok(())
}

/// Resolves an optional `--on` predecessor train and records its build telemetry.
pub(super) fn resolve_build_predecessor(
    home: &Path,
    repo: &Path,
    slug: &str,
    train_name: &str,
    on: Option<&str>,
) -> Result<Option<Predecessor>, String> {
    let Some(on) = on else {
        return Ok(None);
    };
    let loaded = load_predecessor(repo, on, Some(slug))?;
    emit_build_telemetry(
        Some(&default_telemetry_dir(home)),
        train_name,
        &loaded.predecessor,
    )?;
    Ok(Some(loaded.predecessor))
}

fn need_flag(flags: &BTreeMap<String, String>, key: &str, usage: &str) -> Result<String, String> {
    flags
        .get(key)
        .cloned()
        .ok_or_else(|| format!("{usage}\nmissing --{key}"))
}

/// CLI entrypoint for `plangraph land-train speculative-base`.
pub(super) fn run_base_cli(
    home: &Path,
    flags: &BTreeMap<String, String>,
    usage: &str,
) -> Result<Vec<String>, String> {
    let repo = PathBuf::from(need_flag(flags, "repo", usage)?);
    let on = need_flag(flags, "on", usage)?;
    let loaded = load_predecessor(&repo, &on, flags.get("expected-repo").map(String::as_str))?;
    let train_name = flags.get("train").map_or(on.as_str(), String::as_str);
    emit_build_telemetry(
        Some(&default_telemetry_dir(home)),
        train_name,
        &loaded.predecessor,
    )?;
    Ok(vec![
        serde_json::to_string(&loaded).map_err(|e| e.to_string())?
    ])
}

/// CLI entrypoint for `plangraph land-train speculative-land`.
pub(super) fn run_land_cli(
    home: &Path,
    flags: &BTreeMap<String, String>,
    usage: &str,
) -> Result<Vec<String>, String> {
    let repo = PathBuf::from(need_flag(flags, "repo", usage)?);
    let manifest_path = need_flag(flags, "manifest", usage)?;
    let raw = std::fs::read(&manifest_path).map_err(|e| format!("{manifest_path}: {e}"))?;
    let file: SpeculativeManifestFile =
        serde_json::from_slice(&raw).map_err(|e| format!("{manifest_path}: {e}"))?;
    let pred = file
        .predecessor
        .ok_or_else(|| format!("{manifest_path}: manifest has no predecessor"))?;
    let train_name = file.name.or(file.build).unwrap_or_else(|| "unknown".into());
    let candidate_head = file.head.or(file.train_sha);
    let state = PrState::parse(&need_flag(flags, "pr-state", usage)?)?;
    let merge_commit = flags.get("merge-commit").cloned();
    let main_tip = need_flag(flags, "main-tip", usage)?;
    let decision = evaluate_speculative_land(
        &repo,
        &train_name,
        candidate_head.as_deref(),
        &pred,
        &PredecessorPrStatus {
            state,
            merge_commit,
        },
        &main_tip,
        Some(&default_telemetry_dir(home)),
    )?;
    Ok(vec![
        serde_json::to_string(&decision).map_err(|e| e.to_string())?
    ])
}

/// Maps `speculative-land` stdout JSON to its CLI exit code (0 accept, 3 refuse, 4 discard).
pub(super) fn land_exit_code(lines: &[String]) -> i32 {
    if let Some(first) = lines.first() {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(first) {
            return match val["decision"].as_str() {
                Some("refuse") => 3,
                Some("discard") => 4,
                _ => 0,
            };
        }
    }
    0
}
