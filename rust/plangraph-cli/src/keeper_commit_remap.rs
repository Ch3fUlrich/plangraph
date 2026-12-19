//! Compatibility commands for the shared Keeper commit-map administration.

use crate::keeper_commit_map::{is_oid, is_zero, storage};
use serde_json::{json, Value};
use std::{collections::BTreeMap, path::Path};

const USAGE: &str = "usage: plangraph keeper commit-remap load --schema SCHEMA --project PROJECT --map FILE [--apply]\n       plangraph keeper commit-remap resolve --schema SCHEMA --project PROJECT SHA\n       plangraph keeper commit-remap after-main --schema SCHEMA --project PROJECT --repo DIR SHA MAIN_SHA";

/// Translate the original remap arguments and report the same shared alias graph.
pub fn run(env: &BTreeMap<String, String>, args: &[String]) -> Result<Value, String> {
    let [verb, schema_flag, schema, project_flag, project, options @ ..] = args else {
        return Err(USAGE.into());
    };
    if schema_flag != "--schema" || project_flag != "--project" {
        return Err(USAGE.into());
    }
    if !matches!(schema.as_bytes().first(), Some(b'a'..=b'z'))
        || schema.len() > 63
        || schema.starts_with("pg_")
        || !schema
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    {
        return Err("invalid Keeper PostgreSQL schema name".into());
    }
    let mut env = env.clone();
    env.insert("PG_SCHEMA".into(), schema.clone());
    let valid = |sha: &str| is_oid(sha) && !is_zero(sha);
    match (verb.as_str(), options) {
        ("load", [flag, file, rest @ ..])
            if flag == "--map" && (rest.is_empty() || rest == ["--apply"]) =>
        {
            let (report, inserted) =
                storage::load(&env, project, Path::new(file), rest.is_empty())?;
            let mut unmapped = serde_json::from_value::<std::collections::BTreeSet<String>>(
                report["unmapped_shas"].clone(),
            )
            .map_err(|error| error.to_string())?;
            unmapped.extend(
                serde_json::from_value::<Vec<String>>(report["removed_shas"].clone())
                    .map_err(|error| error.to_string())?,
            );
            Ok(json!({
                "project": project,
                "map_sha256": report["digest"],
                "applied": !rest.is_empty(),
                "pairs": report["pairs"],
                "inserted": inserted,
                "mapped_rows": report["mapped_evidence_rows"],
                "unmapped": unmapped,
            }))
        }
        ("resolve", [sha]) if valid(sha) => {
            let aliases = storage::read(&env, project, true)?;
            Ok(json!({"project": project, "sha": sha, "resolved_sha": aliases.resolve(sha)}))
        }
        ("after-main", [flag, repo, sha, main])
            if flag == "--repo" && valid(sha) && valid(main) =>
        {
            let aliases = storage::read(&env, project, true)?;
            let resolved_sha = aliases.resolve(sha);
            let resolved_main = aliases.resolve(main);
            let ancestor = storage::is_ancestor(Path::new(repo), resolved_sha, resolved_main)?;
            Ok(
                json!({"resolved_sha": resolved_sha, "resolved_main": resolved_main, "ancestor": ancestor}),
            )
        }
        _ => Err(USAGE.into()),
    }
}
