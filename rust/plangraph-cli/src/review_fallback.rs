//! Recover a missing review through the legs already admitted by the router.
use super::{print_seat, SeatOutcome};
use pg_worker_core::review_run::{fallback_legs, transport_backoff};
use serde_json::Value;
use std::{collections::HashSet, time::Duration};

/// A pending seat or a negative verdict already has an outcome for this dispatch.
fn missing(seat: &SeatOutcome) -> bool {
    seat.verdict.is_none() && seat.status != "cancelled"
}

/// Retry a transport failure on its assigned leg before falling through.
fn retry_transport(
    seat: &mut SeatOutcome,
    leg: &Value,
    id: &str,
    spawn: &mut impl FnMut(&Value, &str) -> Result<SeatOutcome, String>,
    delay: &mut impl FnMut(Duration),
) -> Result<(), String> {
    for attempt in seat.transport_retries.. {
        let Some(wait) = transport_backoff(attempt)
            .filter(|_| missing(seat) && seat.transport_interrupted && seat.leg == id)
        else {
            break;
        };
        print_seat(seat);
        delay(wait);
        *seat = spawn(leg, id)?;
    }
    Ok(())
}

/// Preserve other seats' family reservations and try admitted MiMo Pro legs last.
pub(super) fn recover(
    seats: &mut [SeatOutcome],
    legs: &[Value],
    first_leg: Option<&str>,
    mut spawn: impl FnMut(&Value, &str) -> Result<SeatOutcome, String>,
    mut delay: impl FnMut(Duration),
) -> Result<(), String> {
    let mut used: HashSet<String> = seats
        .iter()
        .flat_map(|seat| std::iter::once(&seat.leg).chain(&seat.considered_legs))
        .cloned()
        .collect();
    let mut families: HashSet<String> = seats.iter().map(|seat| seat.family.clone()).collect();
    for seat in seats.iter_mut().filter(|seat| missing(seat)) {
        let Some(index) = legs
            .iter()
            .position(|leg| leg["id"] == seat.leg)
            .or_else(|| legs.iter().position(|leg| leg["id"].as_str() == first_leg))
        else {
            continue;
        };
        let original_family = seat.family.clone();
        if let Some(id) = legs[index]["id"].as_str() {
            used.insert(id.into());
            retry_transport(seat, &legs[index], id, &mut spawn, &mut delay)?;
        }
        for leg in fallback_legs(legs) {
            if !missing(seat) {
                break;
            }
            let Some(id) = leg["id"].as_str() else {
                continue;
            };
            let family = leg["family"].as_str().unwrap_or("unknown");
            if (family != original_family && families.contains(family)) || !used.insert(id.into()) {
                continue;
            }
            print_seat(seat);
            *seat = spawn(leg, id)?;
            retry_transport(seat, leg, id, &mut spawn, &mut delay)?;
        }
        families.remove(&original_family);
        families.insert(seat.family.clone());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pg_worker_core::review_split::{SeatVerdict, TestGaming};
    use serde_json::json;

    #[test]
    fn recovery_skips_recorded_attempts_and_tries_deferred_mimo() {
        let legs = [
            json!({"id":"primary", "family":"a"}),
            json!({"id":"early-mimo", "family":"mimo", "model":"mimo-v2.6-pro"}),
            json!({"id":"second", "family":"b"}),
            json!({"id":"third", "family":"c"}),
        ];
        let attempts =
            [&legs[0], &legs[2], &legs[3]].map(|leg| json!({"status":"failed", "leg":leg}));
        let record = json!({"status":"failed", "attempts":attempts});
        let mut seats = [super::super::outcome::evaluate_seat_record(
            1,
            1,
            "",
            &[],
            &record,
            None,
        )];
        let mut launched = Vec::new();
        recover(
            &mut seats,
            &legs,
            Some("primary"),
            |leg, id| {
                launched.push(id.to_owned());
                let record =
                    json!({"status":"failed", "attempts":[{"status":"failed", "leg":leg}]});
                Ok(super::super::outcome::evaluate_seat_record(
                    1,
                    1,
                    "",
                    &[],
                    &record,
                    None,
                ))
            },
            |_| panic!("no transport retry expected"),
        )
        .unwrap();
        assert_eq!(launched, ["early-mimo"]);
    }

    /// Retry resets three times, preserve the other family, and try MiMo Pro last.
    #[test]
    fn review_followup_transport_retries_precede_the_admitted_family_fallbacks() {
        let seat = |id: &str, family: &str, transport_interrupted: bool, verdict| SeatOutcome {
            reviewer: None,
            index: 1,
            total: 2,
            run_id: "run-fixture".into(),
            status: "completed".into(),
            host: None,
            reason: None,
            exit_code: 0,
            leg: id.into(),
            family: family.into(),
            harness: "fixture".into(),
            files_read: None,
            verdict,
            test_gaming: TestGaming::No,
            paths_summary: "all".into(),
            passed: verdict == Some(SeatVerdict::Pass),
            considered_legs: vec![],
            transport_interrupted,
            transport_retries: 0,
        };
        let mut seats = [
            seat("start", "a", true, None),
            seat("other", "b", false, Some(SeatVerdict::Pass)),
        ];
        let legs = [
            json!({"id":"start", "family":"a"}),
            json!({"id":"mimo", "model":"mimo/mimo-v2.6-pro", "family":"mimo"}),
            json!({"id":"reserved", "family":"b"}),
            json!({"id":"next", "family":"c"}),
        ];
        let mut launches = Vec::new();
        let mut waits = Vec::new();
        recover(
            &mut seats,
            &legs,
            Some("start"),
            |leg, id| {
                launches.push(id.to_owned());
                Ok(seat(
                    id,
                    leg["family"].as_str().unwrap(),
                    id == "start",
                    (id == "mimo").then_some(SeatVerdict::Pass),
                ))
            },
            |wait| waits.push(wait.as_secs()),
        )
        .unwrap();
        assert_eq!(launches, ["start", "start", "start", "next", "mimo"]);
        assert_eq!(waits, [1, 2, 4]);
        assert!(seats.iter().all(|seat| seat.passed));
    }
}
