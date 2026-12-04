//! Evaluate deployment policy against the shared classified fleet view.
use super::fleet_view::{Classification, FleetView};
use super::live::Live;
use chrono::NaiveDate;
use serde::Deserialize;
use std::collections::BTreeSet;

const LIMIT_SECONDS: i64 = 86_400;

#[derive(Debug)]
pub struct Exception {
    entry: String,
    expires: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    entry: String,
    until: String,
    decision: String,
    reason: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rules {
    #[serde(default)]
    exception: Vec<Rule>,
}

/// Parse dated exceptions from an explicitly supplied policy input.
pub fn parse_exceptions(text: &str) -> Result<Vec<Exception>, String> {
    let rules: Rules = toml::from_str(text).map_err(|error| format!("exceptions: {error}"))?;
    let mut entries = BTreeSet::new();
    rules
        .exception
        .into_iter()
        .map(|rule| {
            if !entry_key(&rule.entry) || !entries.insert(rule.entry.clone()) {
                return Err(format!(
                    "invalid or duplicate exception entry {}",
                    rule.entry
                ));
            }
            let decision = rule.decision.strip_prefix("D-").unwrap_or_default();
            if decision.is_empty() || !decision.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(format!("exception {} needs a D-id", rule.entry));
            }
            if rule.reason.trim().is_empty() {
                return Err(format!("exception {} needs a reason", rule.entry));
            }
            let next_day = NaiveDate::parse_from_str(&rule.until, "%Y-%m-%d")
                .ok()
                .filter(|day| day.format("%Y-%m-%d").to_string() == rule.until)
                .and_then(|day| day.succ_opt())
                .and_then(|day| day.and_hms_opt(0, 0, 0))
                .ok_or_else(|| {
                    format!(
                        "exception {} has invalid until date {}",
                        rule.entry, rule.until
                    )
                })?;
            Ok(Exception {
                entry: rule.entry,
                expires: next_day.and_utc().timestamp(),
            })
        })
        .collect()
}

fn entry_key(key: &str) -> bool {
    let name = |text: &str| {
        !text.is_empty()
            && !text
                .chars()
                .any(|ch| ch.is_whitespace() || ch.is_control() || matches!(ch, '/' | '*'))
    };
    key.strip_prefix("unit:").is_some_and(name)
        || key
            .strip_prefix("binary:")
            .and_then(|id| id.split_once('/'))
            .is_some_and(|(package, bin)| name(package) && name(bin))
}

#[derive(Debug, PartialEq, Eq)]
pub struct Finding {
    pub code: &'static str,
    pub detail: String,
}

/// Refuse missing host evidence and entries pending for more than 24 hours.
pub fn check(fleet: Option<&FleetView<'_>>, exceptions: &[Exception], now: i64) -> Vec<Finding> {
    let Some(fleet) = fleet.filter(|fleet| !fleet.hosts.is_empty()) else {
        return vec![Finding {
            code: "deploy_hosts_unknown",
            detail: "no expected registry hosts".into(),
        }];
    };
    let mut hosts: Vec<_> = fleet.hosts.iter().collect();
    hosts.sort_by_key(|host| &host.host);
    let mut findings = Vec::new();
    for host in hosts {
        let refusal = match (host.class, host.ledger) {
            (Classification::Counted, Some(_)) => None,
            (Classification::Counted | Classification::Missing, _) => Some("deploy_ledger_missing"),
            (Classification::Stale, _) => Some("deploy_ledger_stale"),
            (Classification::Outdated, _) => Some("deploy_ledger_outdated"),
        };
        if let Some(code) = refusal {
            findings.push(Finding {
                code,
                detail: host.host.clone(),
            });
            continue;
        }
        let Some(ledger) = host.ledger else { continue };
        let mut rows: Vec<_> = ledger.rows.iter().collect();
        rows.sort_by_key(|row| &row.entry.key);
        for row in rows {
            let age = row
                .not_live_since
                .filter(|since| (1..=ledger.written_at.min(now)).contains(since))
                .map(|since| now - since);
            let reason = match (row.entry.state, age) {
                (Live::Live, _) if row.not_live_since.is_none() => continue,
                (Live::Live | Live::Unknown, _) | (_, None) => {
                    "deployment state or age is unverified".into()
                }
                (_, Some(age)) if age <= LIMIT_SECONDS => continue,
                (_, Some(_))
                    if exceptions
                        .iter()
                        .any(|rule| rule.entry == row.entry.key && now < rule.expires) =>
                {
                    continue
                }
                (_, Some(age)) => format!("not live for {age}s"),
            };
            findings.push(Finding {
                code: "deploy_not_live",
                detail: format!("{} {}: {reason}", host.host, row.entry.key),
            });
        }
    }
    findings
}
