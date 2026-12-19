//! Keep review retries within the admitted route after a Go plan refusal.
use pg_worker_core::run::review_quota::is_opencode_go_monthly_limit;
use serde_json::Value;

pub(super) struct Candidates<'a> {
    remaining: &'a [Value],
    attempts: &'a [Value],
    capped_model: Option<&'a str>,
    quota_leg: Option<&'a Value>,
}

impl<'a> Candidates<'a> {
    /// Revisit untried legs displaced by a priority retry while the plan cap still applies.
    pub(super) fn new(record: &'a Value, previous: &'a Value) -> Option<Self> {
        let legs = record["plan"]["legs"].as_array()?;
        let attempts = record["attempts"].as_array()?;
        let capped_model = attempts.iter().find_map(|row| {
            let go = go_model(&row["leg"])?;
            row["skip_reason"]
                .as_str()
                .filter(|reason| is_opencode_go_monthly_limit(reason))
                .map(|_| go)
        });
        let quota_leg = record["reason"]
            .as_str()
            .filter(|reason| pg_worker_core::run::review_quota::is_refusal(reason))
            .map(|_| previous);
        let first = &attempts.first()?["leg"];
        let index = legs.iter().position(|leg| leg["id"] == first["id"])?;
        Some(Self {
            remaining: &legs[index + 1..],
            attempts,
            capped_model,
            quota_leg,
        })
    }

    /// Try the free variant of the capped model before moving across families.
    pub(super) fn legs(&self) -> impl Iterator<Item = &'a Value> + '_ {
        self.remaining
            .iter()
            .filter(|leg| self.preferred(leg))
            .chain(
                pg_worker_core::review_run::fallback_legs(self.remaining)
                    .filter(|leg| !self.preferred(leg)),
            )
    }

    /// Prefer an exact upstream model at another provider or a known Go free alias.
    pub(super) fn preferred(&self, leg: &Value) -> bool {
        let go_free = matches!(
            (self.capped_model, go_model(leg)),
            (Some("muse-ember-1.1-max"), Some("muse-ember-1.1-free"))
                | (Some("subq-savant-1.4-max"), Some("subq-savant-1.4-free"))
        );
        go_free
            || self
                .quota_leg
                .is_some_and(|previous| same_model_elsewhere(previous, leg))
    }

    /// Skip attempts already recorded, including launch refusals.
    pub(super) fn already_tried(&self, leg: &Value) -> bool {
        self.attempts
            .iter()
            .any(|row| row["leg"]["id"] == leg["id"])
    }

    /// Go offers explicit free models on the same namespace as its subscription models.
    pub(super) fn on_capped_plan(&self, leg: &Value) -> bool {
        self.capped_model.is_some()
            && leg["tier"] != "free"
            && go_model(leg).is_some_and(|model| {
                !matches!(model, "muse-ember-1.1-free" | "subq-savant-1.4-free")
            })
    }
}

/// Compare upstream identities without folding different named models into one family.
fn same_model_elsewhere(previous: &Value, candidate: &Value) -> bool {
    let Some((source, model)) = provider_model(previous) else {
        return false;
    };
    provider_model(candidate).is_some_and(|(provider, upstream)| {
        provider != source && upstream == model && previous["family"] == candidate["family"]
    })
}

/// Harness-native models use the harness as the provider of a bare upstream ID.
fn provider_model(leg: &Value) -> Option<(&str, &str)> {
    let model = leg["model"].as_str()?;
    model
        .split_once('/')
        .or_else(|| Some((leg["harness"].as_str()?, model)))
}

/// Read the Go wire model through its OpenCode namespace.
fn go_model(leg: &Value) -> Option<&str> {
    (leg["harness"] == "opencode").then(|| leg["model"].as_str()?.strip_prefix("opencode-go/"))?
}
