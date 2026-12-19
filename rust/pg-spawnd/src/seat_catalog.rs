//! Catalog review quotas and the identity shared by their live runs and reservations.
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    sync::OnceLock,
    time::{Duration, Instant},
};

#[derive(Deserialize)]
pub(super) struct Catalog {
    policy: SeatPolicy,
}

#[derive(Deserialize)]
struct SeatPolicy {
    review_concurrency: Vec<Rule>,
    #[serde(default)]
    review_fallback_order: Vec<String>,
}

impl Catalog {
    /// Read the preferences used to choose among native review alternatives.
    pub(super) fn review_fallback_order(&self) -> &[String] {
        &self.policy.review_fallback_order
    }
}

/// Load the checked-in seat policy once for capacity and fallback selection.
pub(super) fn checked_in() -> &'static Catalog {
    static CATALOG: OnceLock<Catalog> = OnceLock::new();
    CATALOG.get_or_init(|| {
        serde_json::from_str(include_str!("../../../catalog/ai-registry.json"))
            .expect("checked-in seat catalog")
    })
}

#[derive(Deserialize)]
struct Rule {
    provider: String,
    harness: String,
    model_namespace: Option<String>,
    tier: String,
    scope: Scope,
    seats: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Scope {
    Plan,
    Model,
}

pub(super) struct Bucket {
    pub(super) key: String,
    pub(super) limit: usize,
    pub(super) provider: Option<&'static str>,
}

impl Bucket {
    /// Match existing records, including routes planned before catalog admission.
    pub(super) fn contains(&self, leg: &Value) -> bool {
        if self.provider.is_some() {
            catalog_bucket(leg).is_some_and(|bucket| bucket.key == self.key)
        } else {
            leg["id"] == self.key
        }
    }
}

/// Match the route tier explicitly. Promotional model names on a paid account can end in "-free".
pub(super) fn catalog_bucket(leg: &Value) -> Option<Bucket> {
    let model = leg["model"].as_str()?;
    let namespace = model.split_once('/').map(|(provider, _)| provider);
    let harness = leg["harness"].as_str()?;
    let tier = leg["tier"].as_str()?;
    let rule = checked_in().policy.review_concurrency.iter().find(|rule| {
        rule.harness == harness
            && rule.tier == tier
            && rule
                .model_namespace
                .as_deref()
                .is_none_or(|ns| namespace == Some(ns))
    })?;
    let member = match rule.scope {
        Scope::Plan => "",
        Scope::Model => model,
    };
    // Keep slot names bounded while retaining the identity of models that differ in punctuation.
    let key = Sha256::digest([&*rule.provider, tier, member].join("\0"));
    Some(Bucket {
        key: format!("catalog-{key:x}"),
        limit: rule.seats,
        provider: Some(&rule.provider),
    })
}

pub(super) struct Policy {
    limits: BTreeMap<String, usize>,
    pub(super) wait: Duration,
    pub(super) poll: Duration,
}

impl Policy {
    /// Read queue timing and per-leg limits for routes outside a catalog plan.
    pub(super) fn from_plan(plan: &Value) -> Self {
        let doc = &plan["seat_admission"];
        let limits = doc["legs"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(leg, n)| Some((leg.clone(), usize::try_from(n.as_u64()?).ok()?.max(1))))
            .collect();
        let seconds = |key: &str, default: f64| {
            doc[key]
                .as_f64()
                .and_then(|value| Duration::try_from_secs_f64(value).ok())
                .filter(|duration| Instant::now().checked_add(*duration).is_some())
                .unwrap_or_else(|| Duration::from_secs_f64(default))
        };
        Self {
            limits,
            wait: seconds("queue_wait_seconds", 900.0),
            poll: seconds("poll_seconds", 15.0).max(Duration::from_millis(10)),
        }
    }

    /// Retain the catalog bucket identity and honor any tighter explicit bound.
    pub(super) fn bucket(&self, leg: &Value) -> Option<Bucket> {
        let id = leg["id"].as_str()?;
        let explicit = self.limits.get(id).copied();
        if let Some(mut bucket) = catalog_bucket(leg) {
            if let Some(limit) = explicit {
                bucket.limit = bucket.limit.min(limit);
            }
            Some(bucket)
        } else {
            Some(Bucket {
                key: id.into(),
                limit: explicit?,
                provider: None,
            })
        }
    }
}

/// Rank already routed alternatives, keeping healthy legs first and preserving ties.
pub(super) fn fallback_candidates(legs: &[Value], alerts: &Value, order: &[String]) -> Vec<usize> {
    let mut indices: Vec<_> = (0..legs.len()).collect();
    if !order.is_empty() {
        let alerts = alerts.as_array().map_or(&[][..], Vec::as_slice);
        indices.sort_by_key(|&index| {
            let id = &legs[index]["id"];
            let unhealthy = alerts.iter().any(|alert| &alert["leg"] == id);
            let rank = id
                .as_str()
                .and_then(|id| order.iter().position(|entry| entry == id));
            (unhealthy, rank.unwrap_or(usize::MAX))
        });
    }
    indices
}

/// Read the serving provider from the catalog or from the routed model namespace.
pub(super) fn provider(leg: &Value) -> Option<&str> {
    if let Some(provider) = catalog_bucket(leg).and_then(|bucket| bucket.provider) {
        return Some(provider);
    }
    leg["model"]
        .as_str()
        .and_then(|model| model.split_once('/').map(|(namespace, _)| namespace))
        .or_else(|| leg["harness"].as_str())
}

/// Explicit split-review bounds keep the shared quota bucket and can only tighten it.
#[test]
fn alpha_regression_catalog_bound_applies_to_pinned_part() {
    let leg = &serde_json::json!({"id":"opencode-go-muse-ember","harness":"opencode","tier":"subscription","model":"opencode-go/muse-ember"});
    let id = leg["id"].as_str().unwrap();
    let catalog = catalog_bucket(leg).unwrap();
    let plan = serde_json::json!({"seat_admission":{"legs":{(id):1},"queue_wait_seconds":1e100}});
    let policy = Policy::from_plan(&plan);
    let bounded = policy.bucket(leg).unwrap();
    assert_eq!(bounded.key, catalog.key);
    assert_eq!(bounded.limit, 1);
    assert_eq!(policy.wait, Duration::from_secs(900));
}
