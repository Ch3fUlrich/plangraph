//! Counted review-seat acceptance from exact completed run records.
use pg_worker_core::{lane_delete::valid_sha, run::record::valid_run_id};
use serde_json::{json, Value};
use std::{collections::BTreeMap, ops::Range};

const THREE_HOURS: i64 = 3 * 3600;
const DAY: i64 = 24 * 3600;
const TWO_HOURS: f64 = 2.0 * 3600.0;

/// The local journal has no authoritative fleet head-acceptance history.
pub(super) fn report(records: &[Value], since: i64, until: i64) -> Value {
    fold(records, since..until, None)
}

pub(super) fn alert_lines(report: &Value) -> impl Iterator<Item = String> + '_ {
    rows(&report["alerts"]).iter().filter_map(|alert| {
        let at = &alert["at"];
        match alert["kind"].as_str()? {
            "low_acceptance" => Some(format!(
                "ALERT low_acceptance {} {}/{} accepted (first qualified at {at})",
                alert["leg"].as_str()?.escape_debug(),
                alert["accepts"],
                alert["verdicts"]
            )),
            "no_head_accepted" => Some(format!("ALERT no_head_accepted at {at}")),
            _ => None,
        }
    })
}

fn rows(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn is_origin_copy(record: &Value) -> bool {
    record["origin_receipt"] == true || record["overflow_remote"] == true
}

fn completed(status: &Value) -> bool {
    matches!(
        status.as_str(),
        Some("completed" | "succeeded" | "terminated_after_answer")
    )
}

fn serving_leg(record: &Value) -> Option<&str> {
    let attempts = rows(&record["attempts"]);
    // A failed last attempt and a skipped-only path cannot supply a serving leg.
    let leg = match attempts
        .iter()
        .rev()
        .find(|row| row["status"].is_string() && row["status"] != "skipped")
    {
        Some(attempt) if completed(&attempt["status"]) => &attempt["leg"],
        None if attempts.is_empty() => &record["chosen_leg"],
        _ => return None,
    };
    leg["id"]
        .as_str()
        .or_else(|| leg.as_str())
        .filter(|id| !id.trim().is_empty())
}

struct Terminal<'a> {
    leg: Option<&'a str>,
    head: Option<&'a str>,
    ended: f64,
}

fn terminal(record: &Value) -> Option<(&str, Terminal<'_>)> {
    if record["role"] != "review" || !completed(&record["status"]) || is_origin_copy(record) {
        return None;
    }
    let id = record["run_id"].as_str().filter(|id| valid_run_id(id))?;
    let head = record["head_sha"]
        .as_str()
        .filter(|head| valid_sha(head))
        .filter(|_| {
            record["request"]["verdict_binding"].is_null()
                && record["review_binding_error"].is_null()
        });
    Some((
        id,
        Terminal {
            leg: serving_leg(record),
            head,
            ended: record["ended"].as_f64()?,
        },
    ))
}

#[derive(PartialEq)]
struct NativeReview<'a> {
    head: &'a str,
    leg: &'a str,
    accepted: bool,
    round: usize,
}

fn native_review(row: &Value, round: usize) -> Option<NativeReview<'_>> {
    let accepted = match row["verdict"].as_str()? {
        "ACCEPT" => true,
        "REQUEST_CHANGES" => false,
        _ => return None,
    };
    Some(NativeReview {
        head: row["head"].as_str()?,
        leg: row["leg"].as_str()?,
        accepted,
        round,
    })
}

fn joined_reviews<'a>(records: &'a [Value], window: &Range<f64>) -> (Vec<Sample<'a>>, usize) {
    let terminals = || records.iter().filter_map(terminal);
    let mut candidates: BTreeMap<_, _> = terminals()
        .filter(|(_, row)| row.leg.is_some() && window.contains(&row.ended))
        .collect();
    // Check all completed copies of each candidate, including a disagreeing timestamp
    // outside the requested window. Keep only attributes on which the copies agree.
    for (id, row) in terminals() {
        if let Some(selected) = candidates.get_mut(id) {
            if selected.leg != row.leg || selected.ended != row.ended {
                selected.leg = None;
            }
            if selected.head != row.head {
                selected.head = None;
            }
        }
    }

    let mut native = BTreeMap::<_, Option<NativeReview<'_>>>::new();
    for writer in records.iter().filter(|row| {
        row["role"] == "implement" && row["run_kind"] == "native-codex" && !is_origin_copy(row)
    }) {
        // A resumed writer can reset review_rounds while retaining its ordered history.
        for (index, row) in rows(&writer["reviews"]).iter().enumerate() {
            let Some(id) = row["run_id"]
                .as_str()
                .filter(|id| candidates.contains_key(*id))
            else {
                continue;
            };
            let evidence = native_review(row, index + 1);
            native
                .entry(id)
                .and_modify(|prior| {
                    if *prior != evidence {
                        *prior = None;
                    }
                })
                .or_insert(evidence);
        }
    }

    let mut unattributed = 0;
    let mut samples = Vec::new();
    for (id, row) in candidates {
        let Some(leg) = row.leg else {
            unattributed += 1;
            continue;
        };
        let review = native
            .remove(id)
            .flatten()
            .filter(|review| row.head == Some(review.head) && leg == review.leg);
        samples.push(Sample {
            leg,
            ended: row.ended,
            review,
        });
    }
    (samples, unattributed)
}

struct Sample<'a> {
    leg: &'a str,
    ended: f64,
    review: Option<NativeReview<'a>>,
}

#[derive(Default)]
struct Seat {
    verdicts: usize,
    accepts: usize,
    unknown: usize,
    rounds: Vec<usize>,
    first_low_at: Option<f64>,
}

impl Seat {
    fn add(&mut self, review: Option<&NativeReview<'_>>) {
        let Some(review) = review else {
            self.unknown += 1;
            return;
        };
        self.verdicts += 1;
        if review.accepted {
            self.accepts += 1;
            self.rounds.push(review.round);
        }
    }

    fn low(&self) -> bool {
        self.verdicts >= 10 && self.accepts * 100 < self.verdicts * 15
    }

    fn summary(mut self) -> Value {
        self.rounds.sort_unstable();
        let known = self.rounds.len();
        let median = (known > 0)
            .then(|| (self.rounds[(known - 1) / 2] as f64 + self.rounds[known / 2] as f64) / 2.0);
        json!({"verdicts":self.verdicts, "accepts":self.accepts, "unknown_verdicts":self.unknown,
            "accept_rate":(self.verdicts > 0).then(|| self.accepts as f64 / self.verdicts as f64),
            "known_accept_rounds":known, "median_rounds_to_accept":median})
    }
}

type Buckets<'a> = BTreeMap<i64, BTreeMap<&'a str, Seat>>;

fn windows(rows: Buckets<'_>, width: i64) -> Vec<Value> {
    rows.into_iter()
        .map(|(since, legs)| {
            let seats: BTreeMap<_, _> = legs
                .into_iter()
                .map(|(leg, seat)| (leg, seat.summary()))
                .collect();
            json!({"since":since, "until":since + width, "seats":seats})
        })
        .collect()
}

fn bucket(ended: f64, width: i64) -> i64 {
    (ended.floor() as i64).div_euclid(width) * width
}

fn fold(records: &[Value], window: Range<i64>, complete_head_history: Option<&[f64]>) -> Value {
    let window = window.start as f64..window.end as f64;
    let (mut samples, unattributed_unknown_verdicts) = joined_reviews(records, &window);
    samples.sort_unstable_by(|a, b| a.leg.cmp(b.leg).then(a.ended.total_cmp(&b.ended)));
    let mut three_hours = Buckets::new();
    let mut days = Buckets::new();
    // Count all outcomes at the same instant before checking the running rate.
    for batch in samples.chunk_by(|a, b| a.ended == b.ended && a.leg == b.leg) {
        let Sample { leg, ended, .. } = batch[0];
        let short = three_hours
            .entry(bucket(ended, THREE_HOURS))
            .or_default()
            .entry(leg)
            .or_default();
        let daily = days
            .entry(bucket(ended, DAY))
            .or_default()
            .entry(leg)
            .or_default();
        for sample in batch {
            short.add(sample.review.as_ref());
            daily.add(sample.review.as_ref());
        }
        if short.first_low_at.is_none() && short.low() {
            short.first_low_at = Some(ended);
        }
    }
    let mut alerts = Vec::new();
    for (&window_since, seats) in &three_hours {
        for (&leg, seat) in seats {
            // A window that recovers by the end of the report stays clear.
            if let Some(at) = seat.first_low_at.filter(|_| seat.low()) {
                alerts.push(
                    json!({"kind":"low_acceptance", "leg":leg, "window_since":window_since,
                    "at":at, "accepts":seat.accepts, "verdicts":seat.verdicts}),
                );
            }
        }
    }
    let complete = complete_head_history.is_some();
    if let Some(trusted_acceptances) = complete_head_history {
        alerts.extend(silence_alerts(records, window, trusted_acceptances));
    }
    let at = |alert: &Value| alert["at"].as_f64().expect("acceptance alert timestamp");
    alerts.sort_by(|a, b| at(a).total_cmp(&at(b)));
    json!({"windows_3h":windows(three_hours, THREE_HOURS), "days":windows(days, DAY), "alerts":alerts,
        "coverage":{"scope":if complete {"fleet"} else {"local"}, "complete":complete},
        "unattributed_unknown_verdicts":unattributed_unknown_verdicts})
}

fn review_activity(record: &Value, until: f64) -> Option<(f64, f64)> {
    let status = &record["status"];
    let running = status.as_str() == Some("running");
    if record["role"] != "review"
        || is_origin_copy(record)
        || matches!(
            status.as_str(),
            Some(
                "queued"
                    | "queue_claimed"
                    | "dry_run"
                    | "refused"
                    | "skipped"
                    | "planned"
                    | "stalled_no_leg"
            )
        )
    {
        return None;
    }
    let attempts = rows(&record["attempts"]);
    let active = completed(status) && attempts.is_empty()
        || running && record["pid"].as_u64().is_some_and(|pid| pid > 0)
        || attempts
            .iter()
            .any(|row| row["status"] == "running" || completed(&row["status"]));
    let start = record["started"].as_f64().filter(|_| active)?;
    let end = record["ended"]
        .as_f64()
        .or(running.then_some(until))?
        .min(until);
    (start < end).then_some((start, end))
}

fn silence_alerts(
    records: &[Value],
    window: Range<f64>,
    trusted_acceptances: &[f64],
) -> Vec<Value> {
    let mut accepted: Vec<_> = trusted_acceptances
        .iter()
        .copied()
        .filter(|at| window.contains(at))
        .collect();
    accepted.sort_unstable_by(f64::total_cmp);
    let mut activity: Vec<_> = records
        .iter()
        .filter_map(|row| review_activity(row, window.end))
        .collect();
    activity.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
    let mut activity = activity.into_iter().peekable();
    let mut alerts = Vec::new();
    let mut previous = window.start;
    for end in accepted.into_iter().chain([window.end]) {
        let earliest = previous + TWO_HOURS;
        while activity
            .peek()
            .is_some_and(|&(_, stopped)| stopped <= previous)
        {
            activity.next();
        }
        if let Some(&(started, _)) = activity.peek() {
            let at = earliest.max(started);
            if at < end {
                alerts.push(json!({"kind":"no_head_accepted", "at":at}));
            }
        }
        previous = end;
    }
    alerts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn complete_coverage_uses_only_trusted_head_acceptances_to_reset_silence() {
        let head = "a".repeat(40);
        let records = [
            json!({"run_id":"run-seat", "role":"review", "status":"completed", "started":60,
                "ended":120, "head_sha":head, "chosen_leg":{"id":"seat"}}),
            json!({"run_id":"run-writer", "role":"implement", "run_kind":"native-codex",
                "reviews":[{"run_id":"run-seat", "head":head, "leg":"seat", "verdict":"ACCEPT"}]}),
            json!({"run_id":"run-active", "role":"review", "status":"running", "started":7000,
                "attempts":[{"status":"running"}]}),
        ];
        let report = fold(&records, 0..11_000, Some(&[]));
        assert_eq!(report["windows_3h"][0]["seats"]["seat"]["accepts"], 1);
        let silence = |at| json!([{"kind":"no_head_accepted", "at":at}]);
        assert_eq!(report["alerts"], silence(7200.0));
        assert_eq!(fold(&records, 0..7200, Some(&[]))["alerts"], json!([]));
        assert_eq!(
            fold(&records, 0..10_800, Some(&[3600.0]))["alerts"],
            json!([])
        );
        assert_eq!(
            fold(&records, 0..11_000, Some(&[3600.0]))["alerts"],
            silence(10800.0)
        );
        assert_eq!(fold(&records, 0..11_000, None)["alerts"], json!([]));
    }

    #[test]
    fn complete_coverage_without_serving_activity_stays_clear() {
        let records = [
            json!({"role":"review", "status":"queued", "started":100}),
            json!({"role":"review", "status":"running", "started":200,
                "origin_receipt":true, "attempts":[{"status":"running"}]}),
            json!({"role":"implement", "status":"completed", "started":300, "ended":400}),
        ];
        assert_eq!(fold(&records, 0..11_000, Some(&[]))["alerts"], json!([]));
    }
}
