//! Read-only validation of a JSON definition batch by Keeper.

use crate::ci_watch::keeper;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

/// Validate a create batch and print the number of definitions Keeper checked.
pub fn run(env: &BTreeMap<String, String>, args: &[String]) -> i32 {
    let result = match args {
        [check, file, path] if check == "--check" && file == "--file" => {
            validate(env, Path::new(path))
        }
        [file, path, check] if check == "--check" && file == "--file" => {
            validate(env, Path::new(path))
        }
        _ => Err("usage: plangraph keeper define --check --file FILE".into()),
    };
    match result {
        Ok(keys) => {
            println!("checked {} item(s)", keys.len());
            0
        }
        Err(error) => {
            eprintln!("{error}");
            2
        }
    }
}

/// Read the same array or items envelope accepted by the existing define command.
fn validate(env: &BTreeMap<String, String>, path: &Path) -> Result<Vec<String>, String> {
    let input = std::fs::read(path).map_err(|error| format!("read definitions: {error}"))?;
    let payload: Value =
        serde_json::from_slice(&input).map_err(|error| format!("parse definitions: {error}"))?;
    let items = payload
        .as_array()
        .or_else(|| payload["items"].as_array())
        .ok_or("definitions must be an array or an object containing an items array")?;
    if path.file_name().is_some_and(|name| name == "slices.json") {
        for (index, item) in items.iter().enumerate() {
            if item["slice_parent"].is_null() {
                return Err(format!(
                    "item {}: slices.json entries require slice_parent",
                    index + 1
                ));
            }
        }
    }
    keeper::http(env)?.check_items(items)
}
