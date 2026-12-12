//! Counted review-seat acceptance from exact completed run records.
use pg_worker_core::{
    lane_delete::valid_sha,
    run::{record::valid_run_id, review_signal as signal},
};
use serde_json::{json, Value};
use std::{collections::BTreeMap, ops::Range};

const THREE_HOURS: i64 = 3 * 3600;
const DAY: i64 = 24 * 3600;
const TWO_HOURS: f64 = 2.0 * 3600.0;

/// The local journal has no authoritative fleet head-acceptance history.
pub(super) fn report(records: &[Value], since: i64, until: i64) -> Value {
    fold(records, since..until, None, &[])
}

pub(super) fn fleet_report(local: &[Value], fleet: &Value, since: i64, until: i64) -> Value {
    let records = local
        .iter()
        .chain(rows(&fleet["runs"]))
        .cloned()
        .collect::<Vec<_>>();
    let mut coverage = fleet["coverage"].clone();
    let history: Option<Vec<_>> = rows(&fleet["head_acceptances"])
        .iter()
        .map(|row| {
            let head = row["head"].as_str().filter(|id| valid_sha(id))?;
            Some((head, acceptance_time(&row["accepted_at"])?))
        })
        .collect();
    if history.is_none() {
        coverage["complete"] = json!(false);
        if let Some(sources) = coverage["incomplete_sources"].as_array_mut() {
            sources.push(json!("invalid Keeper acceptance history"));
        }
    }
    let history = history.as_deref().filter(|_| coverage["complete"] == true);
    let mut report = fold(
        &records,
        since..until,
        history,
        rows(&fleet["keeper_seats"]),
    );
    report["coverage"] = coverage;
    report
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

pub(super) fn digest(report: &Value) -> Vec<String> {
    let mut lines = Vec::new();
    if report["coverage"]["complete"] != true {
        lines.push(format!(
            "Review acceptance coverage incomplete {}",
            report["coverage"]["incomplete_sources"]
        ));
    }
    if let Some(window) = rows(&report["windows_3h"]).last() {
        let started = window["since"]
            .as_i64()
            .and_then(|seconds| chrono::DateTime::from_timestamp(seconds, 0))
            .map(|date| date.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
            .unwrap_or_else(|| window["since"].to_string());
        for (leg, seat) in window["seats"].as_object().into_iter().flatten() {
            let rate = seat["accept_rate"]
                .as_f64()
                .map_or_else(|| "unknown".into(), |rate| format!("{:.1}%", rate * 100.0));
            lines.push(format!(
                "Review seat {} {}/{} accepts ({rate}) since {started}, median rounds {}",
                leg.escape_debug(),
                seat["accepts"],
                seat["verdicts"],
                seat["median_rounds_to_accept"]
            ));
        }
    }
    lines.extend(alert_lines(report));
    lines
}

fn rows(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn acceptance_time(value: &Value) -> Option<f64> {
    value.as_f64().filter(|n| n.is_finite()).or_else(|| {
        let time = chrono::DateTime::parse_from_rfc3339(value.as_str()?).ok()?;
        Some(time.timestamp_micros() as f64 / 1_000_000.0)
    })
}

struct Terminal<'a> {
    leg: Option<&'a str>,
    head: Option<&'a str>,
    ended: f64,
    keeper_bound: bool,
}

fn terminal(record: &Value) -> Option<(&str, Terminal<'_>)> {
    if record["role"] != "review"
        || record["review_shadow_for"].is_string()
        || !signal::completed(&record["status"])
        || signal::is_origin_copy(record)
    {
        return None;
    }
    let id = record["run_id"].as_str().filter(|id| valid_run_id(id))?;
    let projected = &record["review_terminal"];
    let keeper_bound = projected["keeper_bound"] == true
        || !record["request"]["verdict_binding"].is_null()
        || !record["review_binding_error"].is_null();
    let head = projected["head"]
        .as_str()
        .or_else(|| record["head_sha"].as_str())
        .filter(|head| valid_sha(head));
    Some((
        id,
        Terminal {
            leg: projected["leg"]
                .as_str()
                .or_else(|| signal::serving_leg(record)),
            head,
            ended: record["ended"].as_f64()?,
            keeper_bound,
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

fn native_review<'a>(
    head: Option<&'a str>,
    row: &'a Value,
    round: usize,
) -> Option<NativeReview<'a>> {
    let accepted = match row["verdict"].as_str()? {
        "ACCEPT" => true,
        "REQUEST_CHANGES" => false,
        _ => return None,
    };
    Some(NativeReview {
        head: head?,
        leg: row["leg"].as_str()?,
        accepted,
        round,
    })
}

fn joined_reviews<'a>(
    records: &'a [Value],
    window: &Range<f64>,
    keeper_seats: &'a [Value],
) -> (Vec<Sample<'a>>, usize, BTreeMap<&'a str, f64>) {
    let terminals = || records.iter().filter_map(terminal);
    let mut candidates: BTreeMap<_, _> = terminals().filter(|(_, row)| row.leg.is_some()).collect();
    // Check all completed copies of each candidate, including a disagreeing timestamp
    // outside the requested window. Keep only attributes on which the copies agree.
    for (id, row) in terminals() {
        if let Some(selected) = candidates.get_mut(id) {
            if selected.leg != row.leg || selected.ended != row.ended {
                selected.leg = None;
            }
            if selected.head != row.head || selected.keeper_bound != row.keeper_bound {
                selected.head = None;
            }
        }
    }

    let mut native = BTreeMap::<_, Option<NativeReview<'_>>>::new();
    let mut head_candidates = Vec::new();
    let mut joined_heads = BTreeMap::<&str, f64>::new();
    for writer in records
        .iter()
        .filter(|row| row["role"] == "implement" && !signal::is_origin_copy(row))
    {
        let reviews = if writer["native_review_rounds"].is_array() {
            &writer["native_review_rounds"]
        } else if writer["run_kind"] == "native-codex" {
            &writer["reviews"]
        } else {
            continue;
        };
        // A resumed writer can reset review_rounds while retaining its ordered history.
        for (index, row) in rows(reviews).iter().enumerate() {
            let proof = &row["review_parts_receipt"];
            if proof.is_object() {
                let Some(head) = row["head"].as_str() else {
                    continue;
                };
                let Some(at) = acceptance_time(&row["head_acceptance"]["accepted_at"]) else {
                    continue;
                };
                let Some(records) = proof["seats"].as_array() else {
                    continue;
                };
                let ids: Vec<_> = records.iter().map(|seat| seat["run_id"].clone()).collect();
                if row["verdict"] == "ACCEPT"
                    && row["head_acceptance"]["head"] == head
                    && row["head_acceptance"]["seat_runs"] == json!(ids)
                    && window.contains(&at)
                    && pg_worker_core::review_split::validate_review_join(proof, head, &[])
                        .is_ok_and(|verdict| {
                            verdict == pg_worker_core::review_split::SeatVerdict::Pass
                        })
                    && records.iter().all(|record| {
                        record["run_id"]
                            .as_str()
                            .and_then(|id| candidates.get(id))
                            .is_some_and(|terminal| {
                                terminal.head == record["head_sha"].as_str()
                                    && terminal.leg == record["chosen_leg"]["id"].as_str()
                            })
                    })
                {
                    joined_heads
                        .entry(head)
                        .and_modify(|first| *first = first.min(at))
                        .or_insert(at);
                }
                continue;
            }
            let group_ids = rows(&row["seat_run_ids"]);
            let seats = if group_ids.len() > 1 {
                rows(&row["seats"])
            } else {
                std::slice::from_ref(row)
            };
            if group_ids.len() > 1
                && (seats.len() != group_ids.len()
                    || group_ids
                        .iter()
                        .any(|id| seats.iter().filter(|seat| seat["run_id"] == *id).count() != 1)
                    || seats
                        .iter()
                        .any(|seat| !group_ids.contains(&seat["run_id"])))
            {
                continue;
            }
            let mut ids = Vec::new();
            for seat in seats {
                let Some(id) = seat["run_id"]
                    .as_str()
                    .filter(|id| candidates.contains_key(*id))
                else {
                    continue;
                };
                ids.push(id);
                let evidence = native_review(row["head"].as_str(), seat, index + 1);
                native
                    .entry(id)
                    .and_modify(|prior| {
                        if *prior != evidence {
                            *prior = None;
                        }
                    })
                    .or_insert(evidence);
            }
            if ids.len() == seats.len() && row["verdict"] == "ACCEPT" {
                let gate = &row["head_acceptance"];
                if gate["head"] == row["head"] && gate["seat_runs"] == json!(ids) {
                    if let (Some(head), Some(at)) =
                        (row["head"].as_str(), acceptance_time(&gate["accepted_at"]))
                    {
                        head_candidates.push((head, at, ids));
                    }
                }
            }
        }
    }
    let mut heads = joined_heads;
    for (head, at, ids) in head_candidates {
        if !ids.is_empty()
            && window.contains(&at)
            && ids.iter().all(|id| {
                let row = &candidates[id];
                native.get(id).and_then(Option::as_ref).is_some_and(|seat| {
                    seat.accepted
                        && head == seat.head
                        && row.head == Some(head)
                        && row.leg == Some(seat.leg)
                        && !row.keeper_bound
                })
            })
        {
            heads
                .entry(head)
                .and_modify(|first| *first = first.min(at))
                .or_insert(at);
        }
    }

    let keeper = keeper_seats
        .iter()
        .filter_map(|row| Some((row["seat_run"].as_str()?, row)))
        .collect::<BTreeMap<_, _>>();

    let mut unattributed = 0;
    let mut samples = Vec::new();
    for (id, row) in candidates {
        if !window.contains(&row.ended) {
            continue;
        }
        let Some(leg) = row.leg else {
            unattributed += 1;
            continue;
        };
        let review = if row.keeper_bound {
            keeper.get(id).and_then(|receipt| {
                let head = row.head.filter(|head| receipt["head"] == *head)?;
                Some(NativeReview {
                    head,
                    leg,
                    accepted: receipt["pass"].as_bool()?,
                    round: usize::try_from(receipt["round"].as_u64()?).ok()?,
                })
            })
        } else {
            native
                .remove(id)
                .flatten()
                .filter(|review| row.head == Some(review.head) && leg == review.leg)
        };
        samples.push(Sample {
            leg,
            ended: row.ended,
            review,
        });
    }
    (samples, unattributed, heads)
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

fn fold(
    records: &[Value],
    window: Range<i64>,
    complete_head_history: Option<&[(&str, f64)]>,
    keeper_seats: &[Value],
) -> Value {
    let window = window.start as f64..window.end as f64;
    let (mut samples, unattributed_unknown_verdicts, mut heads) =
        joined_reviews(records, &window, keeper_seats);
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
        for &(head, at) in trusted_acceptances
            .iter()
            .filter(|(_, at)| window.contains(at))
        {
            heads
                .entry(head)
                .and_modify(|first| *first = first.min(at))
                .or_insert(at);
        }
        let acceptances: Vec<_> = heads.into_values().collect();
        alerts.extend(silence_alerts(records, window, &acceptances));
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
    if record["role"] != "review" || signal::is_origin_copy(record) {
        return None;
    }
    let active = record["review_activity"]
        .as_bool()
        .unwrap_or_else(|| signal::active(record));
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
        let report = fold(&records, 0..11_000, Some(&[]), &[]);
        assert_eq!(report["windows_3h"][0]["seats"]["seat"]["accepts"], 1);
        let silence = |at| json!([{"kind":"no_head_accepted", "at":at}]);
        assert_eq!(report["alerts"], silence(7200.0));
        assert_eq!(fold(&records, 0..7200, Some(&[]), &[])["alerts"], json!([]));
        assert_eq!(
            fold(&records, 0..10_800, Some(&[(&head, 3600.0)]), &[])["alerts"],
            json!([])
        );
        assert_eq!(
            fold(&records, 0..11_000, Some(&[(&head, 3600.0)]), &[])["alerts"],
            silence(10800.0)
        );
        assert_eq!(fold(&records, 0..11_000, None, &[])["alerts"], json!([]));
    }

    #[test]
    fn complete_coverage_without_serving_activity_stays_clear() {
        let records = [
            json!({"role":"review", "status":"queued", "started":100}),
            json!({"role":"review", "status":"running", "started":200,
                "origin_receipt":true, "attempts":[{"status":"running"}]}),
            json!({"role":"implement", "status":"completed", "started":300, "ended":400}),
        ];
        assert_eq!(
            fold(&records, 0..11_000, Some(&[]), &[])["alerts"],
            json!([])
        );
    }

    #[test]
    fn fleet_silence_resets_only_after_the_native_head_gate_accepts_the_exact_pair() {
        let head = "a".repeat(40);
        let ids = json!(["run-left", "run-right"]);
        let mut fleet = json!({"coverage":{"scope":"fleet","complete":true},
        "keeper_seats":[], "head_acceptances":[], "runs":[
            {"run_id":"run-left", "role":"review", "status":"completed", "started":100,
             "ended":3000, "review_activity":true, "review_terminal":{"head":head,"leg":"left"}},
            {"run_id":"run-right", "role":"review", "status":"completed", "started":110,
             "ended":3500, "review_activity":true, "review_terminal":{"head":head,"leg":"right"}},
            {"run_id":"run-active", "role":"review", "status":"running", "started":7000,
             "review_activity":true},
            {"run_id":"run-writer", "role":"implement", "native_review_rounds":[
                {"head":head,"verdict":"ACCEPT", "accepted_at":3500, "seat_run_ids":ids,
                 "seats":[{"run_id":"run-left","leg":"left","verdict":"ACCEPT"},
                          {"run_id":"run-right","leg":"right","verdict":"ACCEPT"}]}
            ]}
        ]});
        let report = fleet_report(&[], &fleet, 0, 10_000);
        assert_eq!(report["windows_3h"][0]["seats"]["left"]["accepts"], 1);
        assert_eq!(report["windows_3h"][0]["seats"]["right"]["accepts"], 1);
        assert!(digest(&report)
            .iter()
            .any(|line| line.starts_with("Review seat left 1/1 accepts (100.0%)")));
        let alert = json!([{"kind":"no_head_accepted", "at":7200.0}]);
        assert_eq!(report["alerts"], alert);
        fleet["runs"][3]["native_review_rounds"][0]["head_acceptance"] =
            json!({"head":head, "accepted_at":4000, "seat_runs":ids});
        assert_eq!(fleet_report(&[], &fleet, 0, 10_000)["alerts"], json!([]));
        fleet["runs"][3]["native_review_rounds"][0]["head_acceptance"]["seat_runs"] =
            json!(["run-left"]);
        assert_eq!(fleet_report(&[], &fleet, 0, 10_000)["alerts"], alert);
    }
}
