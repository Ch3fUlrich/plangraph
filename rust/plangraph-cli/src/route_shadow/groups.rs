//! Pinned share and failure rate per group: hand-pinned versus route-chosen attempts, and per leg.
use super::input::Attempt;
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Serialize)]
pub(super) struct Group<'a> {
    pub group: &'static str,
    #[serde(flatten)]
    pub outcome: Outcome,
    pub legs: Vec<LegOutcome<'a>>,
}

#[derive(Serialize)]
pub(super) struct LegOutcome<'a> {
    pub leg: &'a str,
    #[serde(flatten)]
    pub outcome: Outcome,
}

#[derive(Default, Serialize)]
pub(super) struct Outcome {
    pub n: usize,
    pub failed_n: usize,
    pub failure_rate: Option<f64>,
}

impl Outcome {
    fn add(&mut self, row: &Attempt) {
        self.n += 1;
        // Every exit class other than "ok" is a failed attempt.
        self.failed_n += usize::from(row.exit_class != "ok");
        self.failure_rate = Some(self.failed_n as f64 / self.n as f64);
    }
}

/// Rows without a recorded route are neither pinned nor route-chosen and count in no group.
pub(super) fn groups(rows: &[Attempt]) -> Vec<Group<'_>> {
    [("pinned", true), ("routed", false)]
        .into_iter()
        .map(|(group, pinned)| {
            let mut outcome = Outcome::default();
            let mut legs = BTreeMap::<&str, Outcome>::new();
            for row in rows
                .iter()
                .filter(|row| row.route.as_ref().is_some_and(|route| route.pin == pinned))
            {
                outcome.add(row);
                legs.entry(row.leg.as_deref().unwrap_or("unknown"))
                    .or_default()
                    .add(row);
            }
            Group {
                group,
                outcome,
                legs: legs
                    .into_iter()
                    .map(|(leg, outcome)| LegOutcome { leg, outcome })
                    .collect(),
            }
        })
        .collect()
}

/// The pinned share of attempts that recorded a route; None when no attempt did.
pub(super) fn pinned_share(groups: &[Group<'_>]) -> Option<f64> {
    let total: usize = groups.iter().map(|group| group.outcome.n).sum();
    let pinned = groups
        .iter()
        .find(|group| group.group == "pinned")
        .map_or(0, |group| group.outcome.n);
    (total > 0).then(|| pinned as f64 / total as f64)
}
