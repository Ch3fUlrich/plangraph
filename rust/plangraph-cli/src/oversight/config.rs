use serde::Deserialize;
use std::collections::BTreeSet;

pub(super) const BUILTIN: &str = include_str!("checks.toml");
pub(super) const RUNNER_PERIOD: i64 = 60;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Check {
    pub id: String,
    pub signal: String,
    #[serde(rename = "algorithm")]
    _algorithm: Algorithm,
    pub period: i64,
    pub hosts: Vec<String>,
    pub dedup: String,
    pub to: Vec<String>,
    #[serde(default = "clear_default")]
    pub clear_after: u32,
    #[serde(default)]
    pub limit: i64,
    #[serde(default)]
    pub urgent: i64,
}

fn clear_default() -> u32 {
    3
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Algorithm {
    Threshold,
    Rate,
    Absence,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Config {
    pub check: Vec<Check>,
}

impl Config {
    pub fn parse(text: &str) -> Result<Self, String> {
        let config: Self = toml::from_str(text).map_err(|error| error.to_string())?;
        let mut ids = BTreeSet::new();
        for row in &config.check {
            if !valid_id(&row.id)
                || !ids.insert(row.id.as_str())
                || row.signal.is_empty()
                || row.dedup.is_empty()
                || row.period < 0
                || row.clear_after == 0
                || row.hosts.is_empty()
                || row.to.is_empty()
                || !row.to.iter().chain(&row.hosts).all(|name| valid_id(name))
            {
                return Err(format!("invalid or duplicate check row {}", row.id));
            }
        }
        Ok(config)
    }
}

pub(super) fn valid_id(name: &str) -> bool {
    !name.is_empty()
        && !matches!(name, "." | "..")
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.@".contains(&c))
}

impl Check {
    pub fn applies(&self, roles: &BTreeSet<String>) -> bool {
        self.hosts
            .iter()
            .any(|role| role == "all" || roles.contains(role))
    }

    pub fn meta_blind() -> Self {
        Self {
            id: "oversight.blind".into(),
            signal: "evaluator failure".into(),
            _algorithm: Algorithm::Absence,
            period: 0,
            hosts: vec!["all".into()],
            dedup: "oversight.blind:<check>:<host>".into(),
            to: vec!["overseer".into()],
            clear_after: clear_default(),
            limit: 0,
            urgent: 3,
        }
    }

    #[cfg(test)]
    pub fn test(id: &str, period: i64) -> Self {
        Self {
            id: id.into(),
            signal: "fixture".into(),
            _algorithm: Algorithm::Threshold,
            period,
            hosts: vec!["all".into()],
            dedup: id.into(),
            to: vec!["overseer".into()],
            clear_after: clear_default(),
            limit: 0,
            urgent: 0,
        }
    }
}

#[cfg(test)]
#[test]
fn checks_toml_matches_registry() {
    use super::checks::{CHECK_IDS, META_IDS};
    let config = Config::parse(BUILTIN).unwrap();
    let actual: BTreeSet<_> = config.check.iter().map(|row| row.id.as_str()).collect();
    let expected: BTreeSet<_> = CHECK_IDS.iter().chain(META_IDS).copied().collect();
    assert_eq!(actual, expected);
    for row in config.check {
        assert_eq!(
            row.period == 0,
            META_IDS.contains(&row.id.as_str()),
            "{}",
            row.id
        );
        assert!(row.dedup.starts_with(&row.id), "{}", row.id);
    }
}
