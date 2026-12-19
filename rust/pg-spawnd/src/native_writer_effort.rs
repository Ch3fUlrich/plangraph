//! The effort ladder and optional allowlist for a model on the native writer path.
use super::{WRITER_EFFORT, WRITER_MODEL};
use serde::Deserialize;
use serde_json::Value;
use std::{collections::BTreeMap, sync::OnceLock};

#[derive(Deserialize)]
struct Policy {
    models: BTreeMap<String, ModelEfforts>,
}

#[derive(Deserialize)]
struct ModelEfforts {
    supported: Vec<String>,
    allowed_efforts: Option<Vec<String>>,
}

/// Load the checked-in writer effort ladder once.
fn policy() -> &'static Policy {
    static POLICY: OnceLock<Policy> = OnceLock::new();
    POLICY.get_or_init(|| {
        serde_json::from_str(include_str!(
            "../../../configuration/native_writer_efforts.json"
        ))
        .expect("checked-in native writer effort configuration")
    })
}

/// Validate a previously admitted effort against the model's supported ladder.
pub(super) fn recorded_effort(effort: Option<&str>) -> &str {
    effort
        .filter(|value| {
            policy()
                .models
                .get(WRITER_MODEL)
                .is_some_and(|model| model.supported.iter().any(|supported| supported == value))
        })
        .unwrap_or(WRITER_EFFORT)
}

/// Resolve an explicit effort or the writer default using the worker's configuration.
pub(crate) fn writer_effort(card: &Value) -> Result<String, String> {
    let effort = policy().select(WRITER_MODEL, card)?;
    if effort != WRITER_EFFORT
        && !card["effort_decision"]
            .as_str()
            .is_some_and(pg_spawnd::host_policy::valid_decision)
    {
        return Err(format!(
            "effort_needs_decision: card.effort {effort} requires card.effort_decision D-<n>"
        ));
    }
    Ok(effort.to_owned())
}

impl Policy {
    /// Use the chosen model's supported efforts and apply its allowlist to explicit and default efforts.
    fn select<'a>(&self, model: &str, card: &'a Value) -> Result<&'a str, String> {
        let efforts = self.models.get(model).ok_or_else(|| {
            format!("effort_config_invalid: no native writer effort ladder for {model}")
        })?;
        let supported = |value: &str| efforts.supported.iter().any(|effort| effort == value);
        let allowed = efforts
            .allowed_efforts
            .as_ref()
            .unwrap_or(&efforts.supported);
        if let Some(unknown) = allowed.iter().find(|effort| !supported(effort)) {
            return Err(format!(
                "effort_config_invalid: {model} allowlist contains unsupported effort {unknown}"
            ));
        }
        let requested = match &card["effort"] {
            Value::Null => Some(WRITER_EFFORT),
            value => value.as_str(),
        };
        let refusal = match requested.filter(|effort| supported(effort)) {
            Some(effort) if allowed.iter().any(|entry| entry == effort) => return Ok(effort),
            Some(effort) => format!("effort_not_allowed: {model} cannot use {effort}"),
            None => format!("effort_invalid: {model}"),
        };
        let choices = if allowed.is_empty() {
            "none".to_owned()
        } else {
            allowed.join(", ")
        };
        Err(format!("{refusal}. Allowed efforts: {choices}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A configured subset applies to its model only and also governs the default.
    #[test]
    fn writer_effort_applies_the_configured_allowlist_per_model() {
        let policy: Policy = serde_json::from_value(json!({
            "models": {
                "limited": {"supported":["medium","high","xhigh","max"], "allowed_efforts":["medium","max"]},
                "open": {"supported":["medium","high","xhigh","max"]},
                "disabled": {"supported":["medium"], "allowed_efforts":[]}
            }
        }))
        .unwrap();
        assert_eq!(
            policy.select("limited", &json!({"effort":"max"})).unwrap(),
            "max"
        );
        for card in [json!({}), json!({"effort":"xhigh"})] {
            let reason = policy.select("limited", &card).unwrap_err();
            assert!(
                reason.starts_with("effort_not_allowed: limited"),
                "{reason}"
            );
            assert!(reason.ends_with("Allowed efforts: medium, max"), "{reason}");
        }
        assert_eq!(
            policy
                .select("limited", &json!({"effort":"unknown"}))
                .unwrap_err(),
            "effort_invalid: limited. Allowed efforts: medium, max"
        );
        assert_eq!(
            policy.select("open", &json!({"effort":"xhigh"})).unwrap(),
            "xhigh"
        );
        assert!(policy
            .select("disabled", &json!({}))
            .unwrap_err()
            .ends_with("Allowed efforts: none"));
    }
}

/// Recovery records the actual effort even when it exceeds the default.
#[test]
fn alpha_regression_recovery_preserves_max_effort() {
    assert_eq!(recorded_effort(Some("max")), "max");
    assert_eq!(recorded_effort(Some("invalid")), WRITER_EFFORT);
}
