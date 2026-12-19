//! Build and render the spec set for a Keeper key.

mod render;
mod rows;
mod start;

use crate::feeder::{SlowKeeper, Transport};
use std::collections::BTreeMap;
use std::path::Path;

/// Dispatch spec generation, Keeper linking, or validation and brief rendering.
pub fn run(env: &BTreeMap<String, String>, args: &[String]) -> i32 {
    let result = match args {
        [verb, key, repo, plan, flags @ ..]
            if verb == "start" && (flags.is_empty() || flags == ["--link"]) =>
        {
            start::start(key, Path::new(repo), plan).and_then(|references| {
                if !flags.is_empty() {
                    link(
                        &SlowKeeper {
                            env,
                            max_time_secs: 30,
                        },
                        key,
                        &references,
                    )?;
                }
                Ok(references)
            })
        }
        [verb, key, options @ ..] if verb == "render" => render::render(key, options),
        _ => Err(concat!(
            "usage: plangraph spec start PROJECT:KEY PLAN_REPO PLAN_PATH [--link]\n",
            "       plangraph spec render KEY [--head SHA] [--round N] [--findings FILE]"
        )
        .into()),
    };
    match result {
        Ok(references) => {
            println!("{references}");
            0
        }
        Err(error) => {
            eprintln!("spec: {error}");
            2
        }
    }
}

/// Edit both references with the snapshot sequence as the note's concurrency guard.
fn link(keeper: &impl Transport, key: &str, refs: &serde_json::Value) -> Result<(), String> {
    let snapshot = keeper.call(
        "snapshot?fmt=json&open=1&fields=state,design_ref,note&blocks=items",
        None,
    )?;
    let item = snapshot["items"]
        .as_array()
        .and_then(|items| {
            items
                .iter()
                .find(|item| item["key"] == key && item["state"] == "open")
        })
        .ok_or_else(|| format!("Keeper lacks an open item {key}"))?;
    let old_note = match item.get("note") {
        Some(serde_json::Value::Null) => "",
        Some(serde_json::Value::String(note)) => note,
        _ => {
            return Err(format!(
                "Keeper snapshot lacks the definition note for {key}"
            ))
        }
    };
    let source = format!("plan_source: {}", refs["plan_source"].as_str().unwrap());
    let mut lines = old_note
        .lines()
        .filter(|line| !line.starts_with("plan_source: "))
        .collect::<Vec<_>>();
    lines.push(&source);
    let note = lines.join("\n");
    if item["design_ref"] != refs["design_ref"] || old_note != note {
        let base_seq = snapshot["head_seq"]
            .as_u64()
            .ok_or("Keeper snapshot lacks the definition sequence")?;
        keeper.call(
            "apply_ops?fmt=json",
            Some(serde_json::json!({"base_seq": base_seq, "ops": [{
                "op": "edit", "key": key, "fields": {"design_ref": refs["design_ref"], "note": note}
            }]})),
        )?;
    }
    Ok(())
}

/// Split a qualified Keeper key and require a safe single filename stem.
fn key_parts(key: &str) -> Result<(&str, &str), String> {
    let (project, id) = key.split_once(':').ok_or("expected PROJECT:KEY")?;
    if !pg_worker_core::run::record::valid_item_key(key) || !safe_stem(id) {
        return Err("item key cannot name a spec set".into());
    }
    Ok((project, id))
}

/// Accept a simple item ID that names exactly one spec set.
fn safe_stem(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 180
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
}

/// Check for a normal slash-separated repository path suitable for a TSV field.
fn relative_path(path: &str) -> bool {
    pg_worker_core::review_split::valid_diff_path(path)
        && !path.contains(['\\', ':'])
        && path.trim() == path
        && !path.split('/').any(|part| part.is_empty() || part == ".")
}

/// Accept a full Git object ID for a pinned commit.
fn full_sha(sha: &str) -> bool {
    sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit())
}
