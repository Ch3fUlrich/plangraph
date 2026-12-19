//! Submit a prepared plan-order part to the spawner's normal route and placement.

use crate::review::{part_items, place_on_worker_host, spawner_command};
use serde_json::{json, Value};
use std::fs;
use std::path::Path;
use std::process::Stdio;

const USAGE: &str =
    "usage: plangraph launch <writer|seat> --card FILE --prompt-file FILE [--state DIR] [--parent-session NAME]";

/// Return the spawner's exit status and print an input error if dispatch could not start.
pub fn run(args: &[String]) -> i32 {
    if args.is_empty() || args == ["--help"] || args == ["-h"] {
        println!("{USAGE}");
        return 0;
    }
    match launch(args) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("plangraph launch: {error}");
            2
        }
    }
}

/// Forward the exact part roster without pinning a host, leg, or review checkout.
fn launch(args: &[String]) -> Result<i32, String> {
    let (role, options) = match args {
        [kind, options @ ..] if kind == "writer" => ("implement", options),
        [kind, options @ ..] if kind == "seat" => ("review", options),
        _ => return Err(USAGE.into()),
    };
    let (mut card, mut prompt, mut state, mut parent) = (None, None, None, None);
    for pair in options.chunks(2) {
        let [flag, value] = pair else {
            return Err(format!("missing value for {}", pair[0]));
        };
        let slot = match flag.as_str() {
            "--card" => &mut card,
            "--prompt-file" => &mut prompt,
            "--state" => &mut state,
            "--parent-session" => &mut parent,
            _ => return Err(format!("unknown option {flag}")),
        };
        if slot.replace(value.as_str()).is_some() {
            return Err(format!("duplicate option {flag}"));
        }
    }
    let card_path = card.ok_or("--card is required")?;
    let prompt = Path::new(prompt.ok_or("--prompt-file is required")?)
        .canonicalize()
        .map_err(|error| format!("open prompt: {error}"))?;
    let raw = fs::read(card_path).map_err(|error| format!("read card: {error}"))?;
    let mut card: Value =
        serde_json::from_slice(&raw).map_err(|error| format!("read card: {error}"))?;
    normalize_part(&mut card)?;
    let seat = role == "review";
    let native = !seat && card["run_kind"] == "native-codex";
    if let Some(parent) = parent {
        card["parent_session"] = json!(parent);
    }
    if seat {
        place_on_worker_host(&mut card);
    }
    let source = if seat { &card["diff_ref"] } else { &card };
    let repo = source["repo"]
        .as_str()
        .map(Path::new)
        .filter(|repo| repo.is_absolute() && repo.is_dir())
        .ok_or("card must name an absolute source checkout")?;
    if native
        && card["base_ref"]
            .as_str()
            .is_none_or(|base| base.trim().is_empty())
    {
        return Err("native writer card must name base_ref".into());
    }
    if (!native || source.get("head").is_some())
        && !source["head"].as_str().is_some_and(|head| {
            head.len() == 40 && head.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
    {
        return Err("card must name a full commit SHA for the part head".into());
    }
    if seat && source["base"].as_str().is_none_or(str::is_empty) {
        return Err("seat card must name diff_ref.base".into());
    }

    // The spawner reads the same card that passed validation even if the caller changes its file.
    let mut input = tempfile::NamedTempFile::new().map_err(|error| error.to_string())?;
    serde_json::to_writer(input.as_file_mut(), &card).map_err(|error| error.to_string())?;
    let mut card_arg = std::ffi::OsString::from("@");
    card_arg.push(input.path());
    let mut cmd = spawner_command(repo);
    cmd.current_dir(repo);
    if let Some(state) = state {
        cmd.args(["--state", state]);
    }
    cmd.args(["spawn", "--role", role, "--card"])
        .arg(card_arg)
        .arg("--prompt-file")
        .arg(prompt)
        .args(["--wait", "0", "--json"])
        .stdin(Stdio::null());
    if let Some(parent) = parent {
        cmd.args(["--parent-session", parent]);
    }
    if seat {
        let base = source["base"].as_str().expect("validated review base");
        let head = source["head"].as_str().expect("validated review head");
        let families =
            pg_worker_core::writer_families::writer_families(repo, base, head, &[], &|| {
                crate::base_fresh::python_command(Some(repo))
            })?;
        cmd.arg("--seats");
        for family in families {
            cmd.args(["--exclude-family", &family]);
        }
    } else if !native {
        cmd.arg("--cwd").arg(repo);
    }
    cmd.status()
        .map(|status| status.code().unwrap_or(1))
        .map_err(|error| format!("start spawner: {error}"))
}

/// Canonicalize the roster and keep the first item as the spawner's primary key.
fn normalize_part(card: &mut Value) -> Result<(), String> {
    let fields = card.as_object_mut().ok_or("expected a JSON card object")?;
    for field in ["cwd", "host", "leg", "model"] {
        if fields.contains_key(field) {
            return Err(format!("the launcher does not accept a card {field} pin"));
        }
    }
    let raw = fields
        .get("item_keys")
        .cloned()
        .ok_or("item_keys is required")?;
    let keys =
        part_items(serde_json::from_value(raw).map_err(|_| "item_keys must contain strings")?)?;
    let first = keys
        .first()
        .ok_or("item_keys must name at least one item")?;
    for field in ["item", "item_key"] {
        if fields
            .get(field)
            .is_some_and(|value| !value.is_null() && value != first)
        {
            return Err(format!("{field} must match the first member of item_keys"));
        }
    }
    fields.insert("item_key".into(), json!(first));
    fields.insert("item_keys".into(), json!(keys));
    Ok(())
}
