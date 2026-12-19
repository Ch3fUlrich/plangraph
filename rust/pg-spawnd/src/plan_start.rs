//! Start a plan writer or routed review seats through spawner admission.

use crate::{adapter::Adapter, placement};
use pg_worker_core::{
    lane_delete::valid_sha,
    run::record::{valid_item_key, MAX_ITEM_KEYS},
};
use serde_json::{json, Value};
use std::{fs, io::Write, path::Path, time::Duration};

/// Submit the card with the unpinned spawn route and relay the resulting receipt.
pub(crate) fn run(command: &str, args: &[String], out: &mut dyn Write) -> Result<i32, String> {
    let [action, card_file, prompt] = args else {
        return Err(usage(command));
    };
    if action != "start" {
        return Err(usage(command));
    }
    let contents = fs::read(card_file).map_err(|error| format!("cannot read card: {error}"))?;
    let mut card: Value = serde_json::from_slice(&contents)
        .map_err(|error| format!("invalid spawn card: {error}"))?;
    if !card.is_object() {
        return Err("spawn card must be a JSON object".into());
    }
    let seats = command == "seat";
    if seats {
        bind_part(&mut card)?;
    }
    let request = json!({"card": card, "role": if seats { "review" } else { "implement" }});
    let request = request.as_object().expect("spawn request is an object");
    let card = placement::route_card(request)
        .map_err(|error| error.into_error_data().message.to_string())?;
    if seats {
        let reference = &card["diff_ref"];
        let repo = reference["repo"]
            .as_str()
            .map(Path::new)
            .filter(|path| path.is_absolute())
            .ok_or("seat start requires an absolute checkout in diff_ref.repo")?;
        let head = reference["head"]
            .as_str()
            .ok_or("seat start lost the resolved part head")?;
        crate::pre_review::require_local_fast_checks(repo, head)
            .map_err(|error| error.into_error_data().message.to_string())?;
    }
    let mut arguments = placement::route_args_for_card(request, card)
        .map_err(|error| error.into_error_data().message.to_string())?;
    arguments[0] = "spawn".into();
    arguments.extend(["--prompt-file".into(), prompt.to_owned()]);
    if seats {
        arguments.push("--seats".into());
    }
    let state = crate::state::resolve_state(None, |key| std::env::var_os(key))?;
    let (code, bytes, reason) = Adapter(&state)
        .run(
            &arguments,
            Duration::from_secs_f64(placement::SPAWN_ADMISSION_TIMEOUT_SECS),
        )
        .map_err(|error| error.into_error_data().message.to_string())?;
    if serde_json::from_slice::<Value>(&bytes).is_ok_and(|receipt| receipt.is_object()) {
        out.write_all(&bytes).map_err(|error| error.to_string())?;
        if !bytes.ends_with(b"\n") {
            writeln!(out).map_err(|error| error.to_string())?;
        }
        return Ok(code);
    }
    Err(if reason.is_empty() {
        format!("{command} start returned no spawn receipt (exit {code})")
    } else {
        reason
    })
}

/// Check that the review card can identify every item and the exact part head.
fn bind_part(card: &mut Value) -> Result<(), String> {
    let reference = &card["diff_ref"];
    let head_field = if reference.get("repo_id").is_some() {
        "head_sha"
    } else {
        "head"
    };
    let head = reference[head_field]
        .as_str()
        .filter(|sha| valid_sha(sha))
        .ok_or_else(|| {
            format!("seat start requires diff_ref.{head_field} to be a full commit SHA")
        })?
        .to_ascii_lowercase();
    let keys = card["item_keys"]
        .as_array()
        .filter(|keys| {
            (1..=MAX_ITEM_KEYS).contains(&keys.len())
                && keys
                    .iter()
                    .all(|key| key.as_str().is_some_and(valid_item_key))
        })
        .ok_or_else(|| format!("seat start requires 1 to {MAX_ITEM_KEYS} valid item_keys"))?;
    let primary = match card.get("item_key").filter(|key| !key.is_null()) {
        Some(key) if keys.contains(key) => key.clone(),
        Some(_) => return Err("seat start requires item_key to belong to item_keys".into()),
        None => keys[0].clone(),
    };
    card["item_key"] = primary;
    card["diff_ref"][head_field] = json!(head);
    Ok(())
}

/// Show the positional arguments for the selected launcher.
fn usage(command: &str) -> String {
    format!("Usage: pg-spawnd {command} start CARD.json PROMPT.md")
}
