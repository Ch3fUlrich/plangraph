//! Group Keeper's verified landing and witness facts for the post-land review queue.
use chrono::{DateTime, FixedOffset};
use pg_worker_core::lane_delete::valid_sha;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io;

#[derive(Deserialize)]
struct Facts {
    since: DateTime<FixedOffset>,
    landings: Vec<Landing>,
    counted: BTreeSet<Seat>,
    unavailable: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct Landing {
    repo: String,
    pr: u64,
    head: String,
    merge_sha: String,
    merged_at: DateTime<FixedOffset>,
    key: String,
    paths: Vec<String>,
}

#[derive(Deserialize, Eq, Ord, PartialEq, PartialOrd)]
struct Seat {
    repo: String,
    head: String,
    key: String,
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "lowercase")]
enum Class {
    Gate,
    Deploy,
    Auth,
    Secret,
}

#[derive(Serialize)]
struct Head {
    repo: String,
    pr: u64,
    head: String,
    merge_sha: String,
    merged_at: DateTime<FixedOffset>,
    classes: BTreeSet<Class>,
    keys: BTreeSet<String>,
    missing_keys: BTreeSet<String>,
}

fn classify(path: &str, classes: &mut BTreeSet<Class>) {
    if super::go_verify::operator_class(path) {
        classes.insert(Class::Gate);
    }
    if path.starts_with("deploy/") {
        classes.insert(Class::Deploy);
    }
    for component in path.split(|c: char| !c.is_ascii_alphanumeric()) {
        match component {
            "auth" | "authz" | "oauth" | "permissions" | "scopes" => {
                classes.insert(Class::Auth);
            }
            "secret" | "secrets" | "credential" | "credentials" => {
                classes.insert(Class::Secret);
            }
            _ => {}
        }
    }
}

fn project(facts: Facts) -> Result<serde_json::Value, &'static str> {
    let mut groups = BTreeMap::new();
    for landing in facts.landings {
        if landing.merged_at < facts.since {
            continue;
        }
        if landing.pr == 0 || !valid_sha(&landing.head) || !valid_sha(&landing.merge_sha) {
            return Err("invalid merged pull request identity");
        }
        let identity = (landing.repo.clone(), landing.pr, landing.head.clone());
        let row = groups.entry(identity).or_insert_with(|| Head {
            repo: landing.repo.clone(),
            pr: landing.pr,
            head: landing.head.clone(),
            merge_sha: landing.merge_sha.clone(),
            merged_at: landing.merged_at,
            classes: BTreeSet::new(),
            keys: BTreeSet::new(),
            missing_keys: BTreeSet::new(),
        });
        if (row.merge_sha.as_str(), row.merged_at)
            != (landing.merge_sha.as_str(), landing.merged_at)
        {
            return Err("conflicting merge evidence for a pull request head");
        }
        for path in &landing.paths {
            classify(path, &mut row.classes);
        }
        row.keys.insert(landing.key.clone());
        let seat = Seat {
            repo: landing.repo,
            head: landing.head,
            key: landing.key,
        };
        if !facts.counted.contains(&seat) {
            row.missing_keys.insert(seat.key);
        }
    }
    let mut heads: Vec<_> = groups
        .into_values()
        .filter(|row| !row.missing_keys.is_empty())
        .collect();
    heads.sort_by_key(|row| {
        (
            row.classes.first().copied().map_or(4, |class| class as u8),
            row.merged_at,
        )
    });
    Ok(
        serde_json::json!({"since": facts.since, "count": heads.len(), "heads": heads,
        "unavailable": facts.unavailable}),
    )
}

/// The Keeper adapter feeds authenticated facts through stdin. This reducer never discovers evidence.
pub fn run() -> i32 {
    let result = serde_json::from_reader(io::stdin().lock())
        .map_err(|_| "invalid review facts")
        .and_then(project);
    match result {
        Ok(data) => {
            println!("{data}");
            0
        }
        Err(error) => {
            eprintln!("review missing: {error}");
            2
        }
    }
}
