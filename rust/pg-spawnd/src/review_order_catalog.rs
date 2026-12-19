//! Compile the registry's native review priorities for the source and packaged planner.
use pg_worker_core::review_split::REQUIRED_LEGS;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    path::Path,
};

const BUILTIN_CATALOG: &str = include_str!("../../../catalog/ai-registry.json");

#[derive(Deserialize)]
struct Registry {
    policy: Policy,
}

#[derive(Deserialize)]
struct Policy {
    spawner_review_order: Vec<Seat>,
    spawner_review_late: Vec<String>,
    #[serde(default)]
    spawner_seats: BTreeMap<String, Value>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Seat {
    Leg(String),
    Native { harness: Harness },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Harness {
    Codex,
}

impl Seat {
    fn key(&self) -> &str {
        match self {
            Self::Leg(id) => id,
            Self::Native {
                harness: Harness::Codex,
            } => "codex",
        }
    }
}

#[derive(Serialize)]
struct Order<'a> {
    ids: Vec<&'a str>,
    ranks: BTreeMap<&'a str, usize>,
    unlisted: usize,
}

impl<'a> Order<'a> {
    fn new(ids: Vec<&'a str>, late: &BTreeSet<&str>) -> Self {
        let unlisted = ids.len();
        let ranks = ids
            .iter()
            .enumerate()
            .map(|(index, &id)| {
                let rank = if late.contains(id) {
                    unlisted + 2 + index
                } else {
                    index
                };
                (id, rank)
            })
            .collect();
        Self {
            ids,
            ranks,
            unlisted,
        }
    }
}

#[derive(Serialize)]
struct Projection<'a> {
    native: Order<'a>,
    required: Order<'a>,
    probe: Order<'a>,
}

/// Compile native priorities, protected priorities and the active probe candidate order.
fn compile(policy: &Policy) -> Result<Projection<'_>, String> {
    let ids: Vec<&str> = policy.spawner_review_order.iter().map(Seat::key).collect();
    let late: BTreeSet<&str> = policy
        .spawner_review_late
        .iter()
        .map(String::as_str)
        .collect();
    let registered: BTreeSet<&str> = ids.iter().copied().collect();
    let slots = REQUIRED_LEGS
        .iter()
        .flat_map(|(choices, _)| choices.iter().copied());
    if ids.is_empty()
        || registered.len() != ids.len()
        || late.len() != policy.spawner_review_late.len()
        || !late.is_subset(&registered)
        || slots
            .clone()
            .any(|id| !registered.contains(id) || late.contains(id))
    {
        return Err("invalid spawner review order or required review seats".into());
    }
    let reserved: BTreeSet<&str> = slots.clone().collect();
    let required = slots
        .chain(ids.iter().copied().filter(|id| !reserved.contains(id)))
        .collect();
    let native = Order::new(ids, &late);
    let mut seen = BTreeSet::new();
    let mut probe = native
        .ids
        .iter()
        .copied()
        .chain(
            policy
                .spawner_seats
                .iter()
                .filter(|(_, seat)| {
                    seat["roles"]
                        .as_array()
                        .is_some_and(|roles| roles.iter().any(|role| role == "review"))
                })
                .map(|(id, _)| id.as_str()),
        )
        .filter(|id| seen.insert(*id))
        .collect::<Vec<_>>();
    probe.sort_by_key(|id| native.ranks.get(id).copied().unwrap_or(native.unlisted));
    Ok(Projection {
        native,
        required: Order::new(required, &late),
        probe: Order::new(probe, &BTreeSet::new()),
    })
}

/// Keep seats whose model, provider and routing fields can construct a planner candidate.
fn usable_seat(registry: &Value, seat: &Value) -> bool {
    let Some((provider, model)) = seat["model"]
        .as_str()
        .and_then(|model| model.split_once('/'))
    else {
        return false;
    };
    let provider = &registry["providers"][provider.replace('-', "_")];
    let model = &registry["models"][model];
    seat["harness"].is_string()
        && seat["web_access"].is_boolean()
        && seat["roles"]
            .as_array()
            .is_some_and(|roles| roles.iter().all(Value::is_string))
        && provider["tier"].is_string()
        && provider
            .get("trains_on_prompts")
            .is_some_and(|value| value.is_null() || value.is_boolean())
        && model["family"].is_string()
        && model["context_advertised"].as_u64().is_some()
        && model["context_usable"]["tokens"]
            .as_u64()
            .is_some_and(|tokens| tokens > 0)
}

/// Drop unusable catalog seats while retaining their complete neighbors.
fn filtered_catalog(source: &str) -> Result<Value, String> {
    let mut registry: Value = serde_json::from_str(source).map_err(|error| error.to_string())?;
    let Some(policy) = registry.get("policy").and_then(Value::as_object) else {
        return Ok(json!({}));
    };
    if let Some(seats) = policy.get("spawner_seats") {
        let usable: BTreeMap<_, _> = seats
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(_, seat)| usable_seat(&registry, seat))
            .map(|(id, seat)| (id.clone(), seat.clone()))
            .collect();
        registry["policy"]["spawner_seats"] = json!(usable);
    }
    Ok(registry)
}

/// Render a validated source catalog to the shipped rank projection.
fn render(source: &str) -> Result<String, String> {
    let registry: Registry =
        serde_json::from_value(filtered_catalog(source)?).map_err(|error| error.to_string())?;
    let policy = compile(&registry.policy)?;
    serde_json::to_string_pretty(&policy).map_err(|error| error.to_string())
}

/// Verify that each rank order is usable by both review routing and probing.
fn valid_order(order: &Value) -> bool {
    let (Some(ids), Some(ranks), Some(_)) = (
        order["ids"].as_array(),
        order["ranks"].as_object(),
        order["unlisted"].as_u64(),
    ) else {
        return false;
    };
    let mut seen = BTreeSet::new();
    !ids.is_empty()
        && ids.len() == ranks.len()
        && ids.iter().all(|id| {
            id.as_str().is_some_and(|id| {
                seen.insert(id) && ranks.get(id).and_then(Value::as_u64).is_some()
            })
        })
}

/// Prefer the deployed policy when readable and otherwise use this build's catalog.
fn load(path: &Path) -> Result<String, String> {
    if let Ok(source) = std::fs::read_to_string(path) {
        if serde_json::from_str::<Value>(&source).is_ok_and(|value| {
            ["native", "required", "probe"]
                .into_iter()
                .all(|order| valid_order(&value[order]))
        }) {
            return Ok(source);
        }
    }
    render(BUILTIN_CATALOG)
}

/// Bind the Codex slot to its published ID and rank, reserving that slot on collision.
fn bind_codex(order: &mut Value, codex: &str) {
    let ranks = order["ranks"].as_object_mut().unwrap();
    let Some(rank) = ranks.remove("codex") else {
        return;
    };
    let collision = ranks.insert(codex.to_owned(), rank).is_some();
    let ids = order["ids"].as_array_mut().unwrap();
    if collision {
        ids.retain(|id| id != codex);
    }
    for id in ids.iter_mut().filter(|id| **id == "codex") {
        *id = json!(codex);
    }
}

/// Render, recover, or validate the catalog inputs consumed by the planner.
pub(crate) fn execute(args: &[String], out: &mut dyn Write) -> Result<(), String> {
    let output = match args {
        [flag, path] if flag == "--load" => load(Path::new(path))?,
        [flag, path, codex] if flag == "--load" => {
            let mut projection: Value =
                serde_json::from_str(&load(Path::new(path))?).map_err(|error| error.to_string())?;
            for order in ["native", "required", "probe"] {
                bind_codex(&mut projection[order], codex);
            }
            serde_json::to_string(&projection).map_err(|error| error.to_string())?
        }
        [flag, path] if flag == "--catalog" => {
            let data = std::fs::read_to_string(path)
                .ok()
                .and_then(|source| filtered_catalog(&source).ok())
                .unwrap_or_else(|| json!({}));
            serde_json::to_string(&data).map_err(|error| error.to_string())?
        }
        [flag, codex] if flag == "--probe" => {
            let mut order: Value = serde_json::from_str(&render(BUILTIN_CATALOG)?)
                .map_err(|error| error.to_string())?;
            bind_codex(&mut order["probe"], codex);
            serde_json::to_string(&order["probe"]).map_err(|error| error.to_string())?
        }
        [catalog] => {
            let source = std::fs::read_to_string(Path::new(catalog)).map_err(|error| error.to_string())?;
            render(&source)?
        }
        _ => return Err("usage: pg-spawnd render-review-order CATALOG | --load PROJECTION [CODEX_ID] | --catalog CATALOG | --probe CODEX_ID".into()),
    };
    writeln!(out, "{}", output.trim_end()).map_err(|error| error.to_string())
}

#[cfg(test)]
#[path = "review_order_catalog_tests.rs"]
mod tests;
