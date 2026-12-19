//! Dispatch review seats and read their authoritative run records.
use super::{
    completion, fallback, no_verdict, outcome::evaluate_seat_record, spawner_command, ReviewArgs,
    SeatOutcome, SeatVerdict,
};
use crate::review_git::{review_python, ResolvedRange};
use crate::routing_policy::selected_seats;
use pg_worker_core::run::record::run_dir;
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
};

fn extract_records(raw: &Value) -> Result<Vec<Value>, String> {
    if let Some(arr) = raw.as_array() {
        return Ok(arr.clone());
    }
    if let Some(arr) = raw.get("runs").and_then(Value::as_array) {
        return Ok(arr.clone());
    }
    if let Some(arr) = raw.get("seats").and_then(Value::as_array) {
        return Ok(arr.clone());
    }
    if raw.is_object() {
        return Ok(vec![raw.clone()]);
    }
    Err("spawner spawn JSON was neither an object nor a list".to_owned())
}

fn load_authoritative_record(rec: Value, state_dir: Option<&Path>) -> (Value, Option<PathBuf>) {
    let run_id = rec["run_id"].as_str().unwrap_or("").to_owned();
    let run_dir = state_dir.and_then(|state| run_dir(state, &run_id).ok());
    let on_disk = run_dir
        .as_ref()
        .map(|d| d.join("record.json"))
        .filter(|p| p.is_file())
        .and_then(|p| fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str::<Value>(&s).ok());
    (on_disk.unwrap_or(rec), run_dir)
}

/// Spawn a review slot or its one pinned replacement.
#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_one_seat(
    range: &ResolvedRange,
    state_dir: Option<&Path>,
    work_dir: &Path,
    slot: usize,
    total: usize,
    expected_head: &str,
    card: &Value,
    prompt: &str,
    families: &[String],
    paths: &[String],
    args: &ReviewArgs,
    alternate: Option<&str>,
    native: bool,
) -> Result<Vec<SeatOutcome>, String> {
    let card_path = work_dir.join(format!("card-{slot}.json"));
    let prompt_path = work_dir.join(format!("prompt-{slot}.txt"));
    fs::write(
        &card_path,
        serde_json::to_string_pretty(card).map_err(|e| format!("serialize card: {e}"))?,
    )
    .map_err(|e| format!("write {}: {e}", card_path.display()))?;
    fs::write(&prompt_path, prompt).map_err(|e| format!("write {}: {e}", prompt_path.display()))?;

    let raw = if native {
        pg_worker_core::review_split::dispatch_review_seats(
            card,
            prompt,
            families,
            args.wait_s,
            args.dry_run,
            alternate,
            args.seats && alternate.is_none(),
        )?
    } else {
        spawn_legacy_seat(
            range,
            state_dir,
            &card_path,
            &prompt_path,
            card,
            families,
            args,
            alternate,
        )?
    };
    if native
        && !args.dry_run
        && (raw["incomplete"] == true || raw["joined_review_required"] == true)
    {
        return Err(format!(
            "native review seat group {} requires complete joined evidence",
            raw["seat_group"].as_str().unwrap_or("unknown")
        ));
    }
    evaluate_seats(
        &range.source_root,
        &raw,
        native,
        state_dir,
        slot,
        total,
        expected_head,
        paths,
        families,
        args,
        alternate,
    )
}

/// Send a non-Muse seat through the existing fleet placement command.
#[allow(clippy::too_many_arguments)]
fn spawn_legacy_seat(
    range: &ResolvedRange,
    state_dir: Option<&Path>,
    card_path: &Path,
    prompt_path: &Path,
    card: &Value,
    families: &[String],
    args: &ReviewArgs,
    alternate: Option<&str>,
) -> Result<Value, String> {
    let mut cmd = spawner_command(&range.source_root);
    if let Some(st) = state_dir {
        cmd.arg("--state").arg(st);
    }
    cmd.current_dir(&range.source_root);
    cmd.args(["spawn", "--card", &format!("@{}", card_path.display())]);
    cmd.args(["--role", "review"]);
    for fam in families {
        cmd.args(["--exclude-family", fam]);
    }
    cmd.args(["--prompt-file", &prompt_path.display().to_string()]);
    // A workspace review names no cwd: an explicit checkout would pin the seat to this host.
    if card["review_workspace"] != true {
        cmd.args(["--cwd", &range.repo_root.display().to_string()]);
    }
    cmd.args(["--wait", &args.wait_s.to_string()]);
    if args.dry_run {
        cmd.arg("--dry-run");
    }
    if let Some(leg) = alternate {
        cmd.args(["--leg", leg, "--leg-only"]);
    } else if args.seats {
        cmd.arg("--seats");
    }
    cmd.arg("--json");

    let out = cmd
        .output()
        .map_err(|e| format!("failed to run spawner spawn: {e}"))?;
    serde_json::from_slice(&out.stdout).map_err(|e| {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        format!("spawner spawn returned non-JSON ({e}): stderr={stderr} stdout={stdout}")
    })
}

/// Evaluate receipts from either supervisor against the same review criteria.
#[allow(clippy::too_many_arguments)]
fn evaluate_seats(
    source_root: &Path,
    raw: &Value,
    native: bool,
    state_dir: Option<&Path>,
    slot: usize,
    total: usize,
    expected_head: &str,
    paths: &[String],
    families: &[String],
    args: &ReviewArgs,
    alternate: Option<&str>,
) -> Result<Vec<SeatOutcome>, String> {
    let records = extract_records(raw)?;
    let pair = requires_distinct_families(args.seats, alternate);
    let missing_pair = || format!("SEAT {slot}/{total} verdict=MISSING second family");
    if pair && records.len() != 2 {
        return Err(missing_pair());
    }
    let supervisor_pair = native
        && alternate.is_none()
        && raw["seat_group"].is_string()
        && raw["seats"].as_array() == Some(&records)
        && records.len() == 2;
    if !pair && records.len() != 1 && !supervisor_pair {
        return Err(format!(
            "SEAT {slot}/{total}: expected 1 run record, received {}",
            records.len()
        ));
    }
    let outcomes: Vec<SeatOutcome> = records
        .into_iter()
        .map(|rec| {
            let (record, run_dir) = load_authoritative_record(rec, state_dir);
            let seat = evaluate_seat_record(
                slot,
                total,
                expected_head,
                paths,
                &record,
                run_dir.as_deref(),
            );
            if !args.dry_run {
                if let Some(state) = state_dir {
                    no_verdict::book(state, &seat, &record);
                }
            }
            if !args.dry_run && seat.verdict == Some(SeatVerdict::Pending) {
                let state = state_dir.ok_or("review state directory unavailable")?;
                let (path, expected_end) =
                    completion::defer(state, expected_head, &seat.run_id, &record)?;
                println!(
                    "PENDING run={} expected_end={} review_file={}",
                    seat.run_id,
                    expected_end,
                    path.display()
                );
            }
            Ok(seat)
        })
        .collect::<Result<_, String>>()?;
    if pair
        && selected_seats(
            &outcomes
                .iter()
                .map(|seat| seat.family.clone())
                .collect::<Vec<_>>(),
            families,
            &|| review_python(source_root),
        )?
        .is_empty()
    {
        return Err(missing_pair());
    }
    Ok(outcomes)
}

/// Determine whether this spawn has to return a pair of different model families.
fn requires_distinct_families(seats: bool, alternate: Option<&str>) -> bool {
    seats && alternate.is_none()
}

/// The supervisor owns paired recovery. Only an ordinary single seat can use CLI fallback.
pub(super) fn recover_initial_dispatch(
    args: &ReviewArgs,
    seats: &mut [SeatOutcome],
    legs: &[Value],
    first_leg: Option<&str>,
    spawn: impl FnMut(&Value, &str) -> Result<SeatOutcome, String>,
) -> Result<(), String> {
    if args.seats || args.dry_run || seats.len() != 1 {
        return Ok(());
    }
    fallback::recover(seats, legs, first_leg, spawn, std::thread::sleep)
}

/// Approve a review only after every dispatched outcome passes.
pub(super) fn all_seats_passed(outcomes: &[SeatOutcome]) -> bool {
    !outcomes.is_empty() && outcomes.iter().all(|seat| seat.passed)
}

#[cfg(test)]
mod tests {
    use super::super::parse_args;
    use super::*;
    use serde_json::json;

    #[test]
    fn a_pinned_replacement_does_not_have_to_return_a_pair() {
        assert!(requires_distinct_families(true, None));
        assert!(!requires_distinct_families(true, Some("replacement")));
        assert!(!requires_distinct_families(false, None));
    }

    /// A native ordinary review can receive both fallback seats and needs both to pass.
    #[test]
    fn failed_outside_pair_has_no_approval() {
        let head = "a".repeat(40);
        let mut options = vec!["--head".into(), head.clone()];
        let ordinary = parse_args(&options).unwrap().unwrap();
        options.extend(["--item".into(), "demo:A".into()]);
        let required = parse_args(&options).unwrap().unwrap();
        assert!(!ordinary.seats && required.seats);
        let legs = [
            json!({"id":"primary","family":"subq"}),
            json!({"id":"second","family":"xiaomi"}),
            json!({"id":"spare","family":"google"}),
        ];
        let pass = |index: usize| {
            json!({
                "run_id": format!("run-{index}"), "status": "completed", "exit_code": 0,
                "chosen_leg": legs[index],
                "stdout_tail": format!("HEAD: {head}\nFILES READ: item.rs\nTEST-GAMING: no\nVERDICT: PASS\n"),
            })
        };
        for (second, approved) in [
            (
                json!({"run_id":"run-1","status":"failed","exit_code":7,"chosen_leg":legs[1]}),
                false,
            ),
            (pass(1), true),
        ] {
            let group = json!({"seat_group":"seats-fixture", "seats":[pass(0), second]});
            let evaluate = |raw, native, args, alternate| {
                evaluate_seats(
                    &Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."),
                    raw,
                    native,
                    None,
                    1,
                    1,
                    &head,
                    &[],
                    &[],
                    args,
                    alternate,
                )
            };
            assert!(evaluate(&group["seats"], true, &ordinary, None).is_err());
            assert!(evaluate(&group, false, &ordinary, None).is_err());
            assert!(evaluate(&group, true, &ordinary, Some("replacement")).is_err());
            for args in [&ordinary, &required] {
                let mut seats = evaluate(&group, true, args, None).unwrap();
                recover_initial_dispatch(args, &mut seats, &legs, Some("primary"), |_, _| {
                    panic!("paired review must retain the supervisor outcomes")
                })
                .unwrap();
                assert_eq!(
                    seats
                        .iter()
                        .map(|seat| seat.run_id.as_str())
                        .collect::<Vec<_>>(),
                    ["run-0", "run-1"]
                );
                assert_eq!(all_seats_passed(&seats), approved);
            }
        }
    }
}
