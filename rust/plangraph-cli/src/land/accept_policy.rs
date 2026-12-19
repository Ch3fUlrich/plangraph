//! The landing gate's single-seat entries in the shared review route policy.
use chrono::{DateTime, Utc};
use pg_worker_core::run::record::RunRecord;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const SHIPPED_POLICY: &str = include_str!("../../../../src/plangraph/planner/route_policy.json");

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    leg: Option<String>,
    family: Option<String>,
    #[serde(default)]
    different_writer_family: bool,
    effort: Option<String>,
    effort_decision: Option<String>,
    expires_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug)]
pub(super) struct SingleSeats {
    rules: BTreeMap<String, Rule>,
    state: Option<PathBuf>,
}

impl SingleSeats {
    /// Preserve the explicit exact-leg override used by the landing CLI and fixtures.
    pub(super) fn exact(legs: &str, source: &str) -> Self {
        let rules = legs
            .split(',')
            .map(|leg| leg.trim().to_ascii_lowercase())
            .filter(|leg| !leg.is_empty())
            .map(|leg| {
                (
                    format!("{source}:{leg}"),
                    Rule {
                        leg: Some(leg),
                        family: None,
                        different_writer_family: false,
                        effort: None,
                        effort_decision: None,
                        expires_at: None,
                    },
                )
            })
            .collect();
        Self { rules, state: None }
    }

    /// Read the same operator-selected policy as the spawner or the shipped policy.
    pub(super) fn configured() -> Result<Self, String> {
        let state = crate::review::resolve_state_dir(None);
        let now = Utc::now();
        match std::env::var_os("PLANGRAPH_ROUTE_POLICY").filter(|path| !path.is_empty()) {
            Some(path) => Self::load(Path::new(&path), state, now),
            None => Self::parse(SHIPPED_POLICY.as_bytes(), state, now),
        }
    }

    /// Evaluate expiry when loading one gate snapshot. A malformed policy refuses the gate.
    fn load(path: &Path, state: Option<PathBuf>, now: DateTime<Utc>) -> Result<Self, String> {
        std::fs::read(path)
            .map_err(|error| error.to_string())
            .and_then(|bytes| Self::parse(&bytes, state, now))
            .map_err(|error| format!("accept: review policy {}: {error}", path.display()))
    }

    /// Validate the configured entries and keep the ones active at the gate's snapshot time.
    fn parse(bytes: &[u8], state: Option<PathBuf>, now: DateTime<Utc>) -> Result<Self, String> {
        let value: Value = serde_json::from_slice(bytes)
            .map_err(|error| format!("accept: malformed review policy: {error}"))?;
        let policy = value
            .as_object()
            .ok_or("accept: review policy must be an object")?;
        let entries = policy
            .get("_train_part_single_seat")
            .ok_or("missing _train_part_single_seat policy")?;
        let mut rules: BTreeMap<String, Rule> = serde_json::from_value(entries.clone())
            .map_err(|e| format!("accept: train_part_single_seat: {e}"))?;
        for (id, rule) in &rules {
            let token = |value: &str| {
                !value.is_empty()
                    && value
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            };
            if !token(id)
                || (rule.leg.is_none() && rule.family.is_none())
                || rule.leg.as_deref().is_some_and(|leg| !token(leg))
                || rule.family.as_deref().is_some_and(|family| !token(family))
                || rule.effort.as_deref().is_some_and(|effort| !token(effort))
                || rule
                    .effort_decision
                    .as_deref()
                    .is_some_and(|id| !crate::router_batch::decision_id(id))
            {
                return Err(format!("accept: invalid single-seat rule {id:?}"));
            }
        }
        rules.retain(|_, rule| rule.expires_at.is_none_or(|end| now < end));
        Ok(Self { rules, state })
    }

    /// Key a queued review retry by the effective landing rule.
    pub(super) fn key(&self) -> String {
        if self.rules.keys().all(|key| key.starts_with("override:")) {
            let legs: Vec<_> = self
                .rules
                .values()
                .filter_map(|rule| rule.leg.as_deref())
                .collect();
            return format!("{legs:?}");
        }
        format!("{:?}", self.rules)
    }

    /// The first lexicographically identified rule that admits this run and leg.
    pub(super) fn admitting(&self, leg: &str, run: &str, head: &str) -> Option<&str> {
        self.rules.iter().find_map(|(id, rule)| {
            (rule.leg.as_deref().is_none_or(|expected| expected == leg)
                && rule.qualifies(self.state.as_deref(), leg, run, head))
            .then_some(id.as_str())
        })
    }
}

impl Rule {
    /// Bind optional conditions to the launcher's exact completed review run.
    fn qualifies(&self, state: Option<&Path>, leg: &str, run: &str, head: &str) -> bool {
        if self.family.is_none()
            && !self.different_writer_family
            && self.effort.is_none()
            && self.effort_decision.is_none()
        {
            return true;
        }
        let Some(record) = state
            .and_then(|state| RunRecord::read(state, run).ok())
            .map(|record| record.to_value())
            .filter(|record| {
                record["run_id"] == run
                    && record["role"] == "review"
                    && record["status"] == "completed"
                    && record["head_sha"] == head
                    && record["chosen_leg"]["id"] == leg
                    && record["served_model_mismatch"] != true
            })
        else {
            return false;
        };
        self.effort
            .as_ref()
            .is_none_or(|effort| record["chosen_leg"]["effort"] == effort.as_str())
            && self.effort_decision.as_ref().is_none_or(|id| {
                record["effort_decision"] == id.as_str()
                    && record
                        .get("review_requested_effort")
                        .is_none_or(|requested| requested == &record["chosen_leg"]["effort"])
            })
            && (self.family.is_none() && !self.different_writer_family
                || self.matches_family(&record))
    }

    /// Resolve the launcher's family spellings through the same table as the GO verifier.
    fn matches_family(&self, record: &Value) -> bool {
        let Some(reviewer) = reviewer_family(record) else {
            return false;
        };
        let writers: Vec<_> = record["given_writer_families"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|name| !name.trim().is_empty())
            .map(str::to_owned)
            .collect();
        if self.different_writer_family && writers.is_empty() {
            return false;
        };
        let mut names = writers.clone();
        names.push(reviewer.to_owned());
        names.extend(self.family.iter().cloned());
        let resolved = pg_worker_core::writer_families::keeper_families(&names, &|| {
            crate::base_fresh::python_command(None)
        });
        resolved.is_ok_and(|families| {
            let Some(reviewer) = families.get(reviewer) else {
                return false;
            };
            self.family
                .as_ref()
                .is_none_or(|family| families.get(family) == Some(reviewer))
                && (!self.different_writer_family
                    || writers.iter().all(|writer| {
                        families
                            .get(writer)
                            .is_some_and(|family| family != reviewer)
                    }))
        })
    }
}

/// Resolve legacy records with no witness field while preserving explicit non-witnesses.
fn reviewer_family(record: &Value) -> Option<&str> {
    let witness = record
        .get("served_family")
        .unwrap_or(&record["chosen_leg"]["family"]);
    let family = witness.as_str()?.trim();
    (!family.is_empty()
        && !["unknown", "unwitnessed", "unsure"]
            .iter()
            .any(|name| family.eq_ignore_ascii_case(name)))
    .then_some(family)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Explicitly unwitnessed runs cannot use the route's declared family for admission.
    #[test]
    fn single_seat_family_respects_unwitnessed_records() {
        for witness in [
            json!("unknown"),
            json!("UNSURE"),
            json!("unwitnessed"),
            json!(null),
            json!(""),
        ] {
            let record = json!({"served_family":witness,"chosen_leg":{"family":"fixture"}});
            assert_eq!(reviewer_family(&record), None);
        }
        assert_eq!(
            reviewer_family(&json!({"chosen_leg":{"family":"legacy"}})),
            Some("legacy")
        );
    }
    /// Policy changes apply to the same receipt without a new landing binary.
    #[test]
    fn single_seat_configuration_changes_eligibility() {
        let directory = tempfile::tempdir().unwrap();
        let policy = directory.path().join("route.json");
        let now = "2026-12-14T00:00:00Z".parse().unwrap();
        assert!(SingleSeats::load(&policy, None, now).is_err());
        for leg in ["other-review", "fixture-review"] {
            std::fs::write(
                &policy,
                json!({"_train_part_single_seat":{"rule-v1":{"leg":leg}}}).to_string(),
            )
            .unwrap();
            let seats = SingleSeats::load(&policy, None, now).unwrap();
            assert_eq!(
                seats.admitting("fixture-review", "run-1", "head"),
                (leg == "fixture-review").then_some("rule-v1")
            );
        }
    }

    /// An explicit policy without the train rule must refuse single-seat admission.
    #[test]
    fn a_replacement_policy_must_define_the_train_seat_rules() {
        let directory = tempfile::tempdir().unwrap();
        let policy = directory.path().join("route.json");
        let now = "2026-12-14T00:00:00Z".parse().unwrap();
        std::fs::write(&policy, "{}").unwrap();
        let error = SingleSeats::load(&policy, None, now).unwrap_err();
        assert!(error.contains("_train_part_single_seat"), "{error}");
        assert!(error.contains("route.json"), "{error}");
    }

    /// Check that conditional admission binds the decision, effort, head, and expiry.
    #[test]
    fn a_conditional_rule_requires_exact_run_evidence_and_expires_at_its_boundary() {
        let state = tempfile::tempdir().unwrap();
        let run = "run-fixture";
        let path = state.path().join("runs").join(run);
        std::fs::create_dir_all(&path).unwrap();
        let head = "a".repeat(40);
        let leg = "fixture-review";
        let config = json!({
            "_train_part_single_seat": {"conditional": {
                "leg": leg,
                "effort": "high",
                "effort_decision": "D-42",
                "expires_at": "2026-12-15T00:00:00Z"
            }}
        })
        .to_string();
        let gate = |time: &str| {
            SingleSeats::parse(
                config.as_bytes(),
                Some(state.path().into()),
                time.parse().unwrap(),
            )
            .unwrap()
        };
        let before = gate("2026-12-14T23:59:59Z");
        assert_eq!(before.admitting(leg, run, &head), None);
        for (effort, decision, requested, accepted) in [
            ("medium", "D-42", Some(json!("medium")), false),
            ("high", "D-41", Some(json!("high")), false),
            ("high", "D-42", Some(json!("xhigh")), false),
            ("high", "D-42", Some(json!(123)), false),
            ("high", "D-42", Some(json!("high")), true),
            ("high", "D-42", None, true),
        ] {
            let mut rec = json!({
                "run_id": run, "role": "review", "status": "completed", "head_sha": head,
                "chosen_leg": {"id": leg, "effort": effort}, "effort_decision": decision
            });
            if let Some(requested) = requested {
                rec["review_requested_effort"] = requested;
            }
            std::fs::write(path.join("record.json"), rec.to_string()).unwrap();
            assert_eq!(
                before.admitting(leg, run, &head),
                accepted.then_some("conditional")
            );
        }
        assert_eq!(before.admitting(leg, run, &"b".repeat(40)), None);
        assert_eq!(
            gate("2026-12-15T00:00:00Z").admitting(leg, run, &head),
            None
        );
    }

    /// The spawner reliability guide lists the same IDs and seat legs as the shipped policy.
    #[test]
    fn documented_single_seats_match_the_route_policy() {
        let config: Value = serde_json::from_str(include_str!(
            "../../../../src/plangraph/planner/route_policy.json"
        ))
        .unwrap();
        let rules: BTreeMap<String, Rule> =
            serde_json::from_value(config["_train_part_single_seat"].clone()).unwrap();
        let configured: Vec<_> = rules
            .iter()
            .map(|(id, rule)| {
                let target = rule.leg.as_ref().or(rule.family.as_ref()).unwrap();
                let mut conditions = Vec::new();
                if rule.different_writer_family {
                    conditions.push("a different writer family".to_owned());
                }
                if let Some(effort) = &rule.effort {
                    conditions.push(format!("effort `{effort}`"));
                }
                if let Some(decision) = &rule.effort_decision {
                    conditions.push(format!("decision `{decision}`"));
                }
                if let Some(end) = rule.expires_at {
                    conditions.push(format!("expiry `{}`", end.to_rfc3339()));
                }
                let conditions = if conditions.is_empty() {
                    String::new()
                } else {
                    format!(" with {}", conditions.join(", "))
                };
                format!("- `{id}` uses `{target}`{conditions}.")
            })
            .collect();
        let documented: Vec<_> = include_str!("../../../../docs/spawner-reliability.md")
            .lines()
            .skip_while(|line| *line != "## Train part single-seat rules")
            .skip(1)
            .skip_while(|line| line.is_empty())
            .take_while(|line| line.starts_with("- `"))
            .collect();
        assert!(!configured.is_empty());
        assert_eq!(documented, configured);
    }
}
