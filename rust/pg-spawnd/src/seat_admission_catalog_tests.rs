use super::catalog::catalog_bucket;
use super::*;

const AGY: &str = "agy-gemini-4-hydrogen-high";
const MUSE: &str = "opencode-go-muse-ember";
const SUBQ: &str = "opencode-go-subq-savant";

/// Provider prefixes must never reintroduce a shared cap for unrelated free models.
#[test]
fn registry_only_declares_plan_and_model_seat_limits() {
    let catalog: Value =
        serde_json::from_str(include_str!("../../../catalog/ai-registry.json")).unwrap();
    assert!(catalog["policy"].get("free_concurrency").is_none());
}

/// A review can move from a full subscription account to an available provider.
#[test]
fn six_catalog_reviews_share_paid_opencode_go_and_agy() {
    let state = tempfile::tempdir().unwrap();
    let muse = json!({"id": MUSE, "model": "opencode-go/muse-ember-1.1-free",
                      "harness":"opencode", "tier":"subscription", "family":"muse"});
    let subq = json!({"id": SUBQ, "model": "opencode-go/subq-savant-1.4-free",
                      "harness":"opencode", "tier":"subscription", "family":"subq"});
    let hydrogen = json!({"id": AGY, "model":"gemini-4-hydrogen-high",
                          "harness":"agy", "tier":"subscription", "family":"gemini"});
    let plan = |first: &Value| {
        json!({
            "first_leg":first, "legs":[first, hydrogen],
            "seat_admission":{"queue_wait_seconds":60, "poll_seconds":1}
        })
    };
    let mut held = Vec::new();
    let mut legs = Vec::new();
    for first in [&muse, &subq].into_iter().cycle().take(6) {
        let result = admit(state.path(), plan(first), &mut Immediate)
            .unwrap_or_else(|error| panic!("{}", error.into_error_data().message));
        legs.push(result.0["first_leg"]["id"].clone());
        held.push(
            result
                .1
                .expect("a catalog-bound review holds a reservation"),
        );
    }
    assert_eq!(legs, [MUSE, SUBQ, MUSE, SUBQ, AGY, AGY]);
}

/// Catalog order chooses between available alternatives without admitting absent legs.
#[test]
fn a_catalog_review_leg_can_lead_the_native_fallback() {
    let state = tempfile::tempdir().unwrap();
    let original = json!({
        "id": MUSE, "model": "opencode-go/muse-ember-1.1-free",
        "harness": "opencode", "tier": "subscription", "family": "muse"
    });
    let hydrogen = json!({
        "id": AGY, "model": "gemini-4-hydrogen-high",
        "harness": "agy", "tier": "subscription", "family": "gemini"
    });
    let new_leg = json!({
        "id": "fixture-catalog-review", "model": "opencode/fixture-catalog-review",
        "harness": "opencode", "tier": "free", "family": "fixture"
    });
    let mut registry: Value =
        serde_json::from_str(include_str!("../../../catalog/ai-registry.json")).unwrap();
    registry["policy"]["review_fallback_order"] = json!(["absent-review-leg", new_leg["id"], AGY]);
    let catalog: catalog::Catalog = serde_json::from_value(registry).unwrap();
    let plan = json!({
        "first_leg": original, "legs": [original, hydrogen, new_leg],
        "seat_admission": {"queue_wait_seconds": 60}
    });
    let limit = catalog_bucket(&original).expect("catalog plan").limit;
    let held: Vec<_> = (0..limit)
        .map(|_| {
            reserve_now(state.path(), &original, &Value::Null)
                .unwrap_or_else(|error| panic!("{}", error.into_error_data().message))
                .expect("the original plan has capacity")
        })
        .collect();

    let (legacy, slot) = admit_with_order(state.path(), plan.clone(), &mut Immediate, &[])
        .unwrap_or_else(|error| panic!("{}", error.into_error_data().message));
    assert_eq!(legacy["first_leg"], hydrogen);
    assert!(slot.is_some());
    drop(slot);

    let (admitted, slot) = admit_with_order(
        state.path(),
        plan.clone(),
        &mut Immediate,
        catalog.review_fallback_order(),
    )
    .unwrap_or_else(|error| panic!("{}", error.into_error_data().message));
    assert_eq!(admitted["first_leg"], new_leg);
    assert_eq!(admitted["legs"], json!([new_leg, original, hydrogen]));
    assert!(slot.is_some());
    drop(slot);

    let mut unhealthy = plan;
    unhealthy["review_health_alerts"] = json!([{"leg":new_leg["id"]}]);
    let (admitted, slot) = admit_with_order(
        state.path(),
        unhealthy,
        &mut Immediate,
        catalog.review_fallback_order(),
    )
    .unwrap_or_else(|error| panic!("{}", error.into_error_data().message));
    assert_eq!(admitted["first_leg"], hydrogen);
    assert!(slot.is_some());
    drop(held);
}

struct Immediate;

impl Ports for Immediate {
    fn route(&mut self) -> Result<Value, ToolError> {
        panic!("another provider has room in the current route");
    }

    fn now(&self) -> f64 {
        1000.0
    }

    fn sleep(&mut self, _: Duration) {
        panic!("the review must start without waiting");
    }

    /// Simulate an ordinary unpinned review.
    fn can_switch(&self) -> bool {
        true
    }
}

/// Free seats for different models can run together, including aliases of a capped model.
#[test]
fn keyless_opencode_caps_each_model_and_shares_its_aliases() {
    let state = tempfile::tempdir().unwrap();
    let one = |id, model| {
        json!({
            "id": id, "model": model, "harness": "opencode", "tier": "free"
        })
    };
    let deepseek = one("deepseek-free", "opencode/deepseek-v4.1-flash-free");
    let alias = one("deepseek-alias", "opencode/deepseek-v4.1-flash-free");
    let another = one("other-free", "opencode/other-free");
    let held = reserve_now(state.path(), &deepseek, &Value::Null)
        .unwrap_or_else(|error| panic!("{}", error.into_error_data().message));
    assert!(held.is_some());
    let result = reserve_now(state.path(), &alias, &Value::Null);
    assert!(result.is_err_and(|err| is_queue_refusal(&err)));
    let other = reserve_now(state.path(), &another, &Value::Null)
        .unwrap_or_else(|error| panic!("{}", error.into_error_data().message));
    assert!(other.is_some());
}

/// Route evidence aggregates active reviews across the provider's models and plans.
#[test]
fn route_reports_live_seats_by_provider() {
    let active = |model, tier| {
        json!({
            "role": "review", "status": "running",
            "plan": {"first_leg": {"id": model, "model": model, "tier": tier, "harness": "opencode"}}
        })
    };
    let first = active("opencode-go/muse-ember-1.1-free", "subscription");
    let second = active("opencode-go/deepseek-v4.1-flash", "subscription");
    let mut preview = active("opencode-go/beam-free", "free");
    preview["dry_run"] = json!(true);
    let mut plan = json!({});
    report_usage(&mut plan, &[first, second, preview]);
    assert_eq!(
        plan["seat_admission"]["in_use_by_provider"],
        json!({"opencode-go": 2})
    );
}

/// Two different providers can share the OpenCode executable without sharing admission.
#[test]
fn a_queued_review_can_take_another_provider_on_the_same_harness() {
    struct Rerouted(f64, Value);

    impl Ports for Rerouted {
        fn route(&mut self) -> Result<Value, ToolError> {
            Ok(self.1.clone())
        }

        fn now(&self) -> f64 {
            self.0
        }

        fn sleep(&mut self, duration: Duration) {
            self.0 += duration.as_secs_f64();
        }
    }

    let state = tempfile::tempdir().unwrap();
    let original = json!({
        "id":"deepseek-free", "model":"opencode/deepseek-v4.1-flash-free",
        "harness":"opencode", "tier":"free"
    });
    let alternative = json!({
        "id":"muse", "model":"opencode-go/muse-ember-1.1-free",
        "harness":"opencode", "tier":"subscription"
    });
    let plan = |leg: &Value| {
        json!({
            "first_leg":leg, "legs":[leg],
            "seat_admission":{"queue_wait_seconds":60, "poll_seconds":1}
        })
    };
    let mut ports = Rerouted(1000.0, plan(&alternative));
    let _occupied = admit(state.path(), plan(&original), &mut ports)
        .unwrap_or_else(|error| panic!("{}", error.into_error_data().message))
        .1
        .expect("free leg holds a reservation");
    let (admitted, slot) = admit(state.path(), plan(&original), &mut ports)
        .unwrap_or_else(|error| panic!("{}", error.into_error_data().message));
    assert_eq!(admitted["first_leg"], alternative);
    assert!(slot.is_some());
    assert_eq!(ports.now(), 1001.0);
}

/// A locked alternative bucket leaves the weak pair available for smart routing.
#[test]
fn alpha_regression_smart_alternative_lock_timeout_uses_weak_pair() {
    let state = tempfile::tempdir().unwrap();
    let primary =
        json!({"id":MUSE,"model":"opencode-go/muse","harness":"opencode","tier":"subscription"});
    let alternative =
        json!({"id":AGY,"model":"gemini-4-hydrogen-high","harness":"agy","tier":"subscription"});
    let held = reserve_now(state.path(), &primary, &json!({"legs":{(MUSE):1}}))
        .ok()
        .flatten()
        .unwrap();
    let bucket = catalog_bucket(&alternative).unwrap();
    let directory = slots::slot_dir(state.path(), &bucket.key);
    std::fs::create_dir_all(&directory).unwrap();
    let _lock = pg_worker_core::lockfile::try_lock(&directory.join(LOCK_NAME))
        .unwrap()
        .unwrap();
    let plan = json!({
        "first_leg":primary, "legs":[primary,alternative],
        "reasons":["smart_review_muse_seat"], "smart_review_candidates":[AGY],
        "seat_admission":{"legs":{(MUSE):1},"queue_wait_seconds":0.05}
    });
    assert!(matches!(
        admit_review_route(state.path(), &crate::placement::Args::default(), plan),
        Ok(ReviewRoute::WeakPair)
    ));
    drop(held);
}
