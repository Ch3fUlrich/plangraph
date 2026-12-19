//! Persist the train cap and the review wait attached to each exact candidate.
use super::split::{TrainSize, MAX_SIZE, MIN_SIZE};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

const REVIEW_WAIT: i64 = 1800;

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct ParkedPart {
    pub(super) pr: u64,
    pub(super) head: String,
    pub(super) train: String,
    pub(super) writer_run: Option<String>,
    pub(super) part_receipt: super::train::PartReceipt,
    pub(super) tests: BTreeSet<String>,
    pub(super) log: String,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(super) items: BTreeSet<String>,
}

#[derive(Default, Deserialize, Serialize)]
pub(super) struct Pace {
    size: TrainSize,
    published_results: BTreeSet<String>,
    waiting_review: BTreeMap<String, i64>,
    #[serde(default)]
    split_evidence: BTreeMap<String, (Vec<u64>, String)>,
    #[serde(default)]
    parked_parts: BTreeMap<String, ParkedPart>,
    #[serde(default)]
    recovered_trains: BTreeSet<String>,
}

impl Pace {
    /// Read the prior cap and review starts under the caller's train lock.
    pub(super) fn read(path: &Path) -> Result<Self, String> {
        let pace: Self = match std::fs::read(path) {
            Ok(data) => serde_json::from_slice(&data).map_err(|error| error.to_string())?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(error) => return Err(error.to_string()),
        };
        if !(MIN_SIZE..=MAX_SIZE).contains(&pace.size.0) {
            return Err("train cap outside its supported bounds".into());
        }
        Ok(pace)
    }

    /// Keep observations idempotent when the controller restarts.
    pub(super) fn save(&self, path: &Path) -> Result<(), String> {
        let data = serde_json::to_vec(self).map_err(|error| error.to_string())?;
        pg_worker_core::run::record_io::atomic_write_private(path, &data)
            .map_err(|error| error.to_string())
    }

    /// Current adaptive selection cap.
    pub(super) fn cap(&self) -> usize {
        self.size.0
    }

    /// A train test changes the cap at most once per tested head.
    pub(super) fn record(&mut self, head: &str, green: bool) {
        if self.published_results.insert(head.into()) {
            self.size = self.size.after(green);
        }
    }

    /// Keep the recovery input for the frozen red head across publication retries.
    pub(super) fn split(&mut self, head: &str, hints: &[u64], log: &str) -> super::parallel::Ci {
        let (hints, log) = self
            .split_evidence
            .entry(head.into())
            .or_insert_with(|| (hints.to_vec(), crate::ci_watch::logs::scrub(log)));
        super::parallel::Ci::Red {
            hints: hints.clone(),
            log: log.clone(),
        }
    }

    /// Preserve the original repair handoff once per failed part head.
    pub(super) fn park_part(&mut self, part: ParkedPart) -> &ParkedPart {
        self.parked_parts.entry(part.head.clone()).or_insert(part)
    }

    /// A new head carrying a new receipt can re-enter while the red head remains parked.
    pub(super) fn part_is_parked(&self, head: &str) -> bool {
        self.parked_parts.contains_key(head)
    }

    /// Retire a red train observation after its replacements have been published.
    pub(super) fn record_recovery(&mut self, head: String) {
        self.recovered_trains.insert(head);
    }

    /// A retired red candidate no longer reserves unrelated parts or CI capacity.
    pub(super) fn recovered(&self, head: &str) -> bool {
        self.recovered_trains.contains(head)
    }
    /// Park a candidate when it has been green and waiting for an ACCEPT for half an hour.
    pub(super) fn review_parked(&mut self, head: &str, accepted: bool, now: i64) -> bool {
        if accepted {
            self.waiting_review.remove(head);
            return false;
        }
        let since = self.waiting_review.entry(head.into()).or_insert(now);
        now.saturating_sub(*since) >= REVIEW_WAIT
    }

    /// Only ongoing review waits can occupy a train slot.
    pub(super) fn parked(&self, head: &str, now: i64) -> bool {
        self.waiting_review
            .get(head)
            .is_some_and(|since| now.saturating_sub(*since) >= REVIEW_WAIT)
    }
}

#[cfg(test)]
#[test]
fn pace_and_review_parking_survive_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pace.json");
    let mut pace = Pace::read(&path).unwrap();
    assert_eq!(pace.cap(), 4);
    pace.record("red", false);
    let split = pace.split("red", &[3], "original evidence");
    pace.record_recovery("retired".into());
    assert!(!pace.review_parked("held", false, 1000));
    pace.save(&path).unwrap();
    let mut pace = Pace::read(&path).unwrap();
    assert_eq!(pace.split("red", &[2], "later evidence"), split);
    assert!(pace.recovered("retired"));
    assert!(!pace.recovered("red"));
    pace.record("red", false);
    assert_eq!(pace.cap(), 2);
    assert!(pace.review_parked("held", false, 2800));
    assert!(!pace.review_parked("next", false, 2800));
    assert!(!pace.review_parked("held", true, 2801));
    for i in 0..10 {
        pace.record(&format!("green-{i}"), true);
    }
    assert_eq!(pace.cap(), 8);
}
