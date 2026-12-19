//! `plangraph review` command: check freshness, read writer families, split oversize diffs,
//! spawn review seats via the spawner route, parse verdicts/test-gaming, and write land approvals.
use crate::atomic;
use crate::review_git::{
    measure_diff_files, review_python, with_review_range, writer_groups, ResolvedRange, WriterGroup,
};
use pg_worker_core::review_split::{
    group_banner, plan_groups_from_measured, SeatVerdict, TestGaming,
};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "review_args.rs"]
mod args;
pub use args::{parse_args, usage};
#[path = "review_seat_completion.rs"]
mod completion;
#[path = "review_dispatch.rs"]
mod dispatch;
#[path = "review_fallback.rs"]
mod fallback;
#[path = "review_gate.rs"]
mod gate;
#[path = "review_no_verdict.rs"]
mod no_verdict;
#[path = "review_outcome.rs"]
mod outcome;
#[path = "review_part_report.rs"]
mod part_report;
use dispatch::{all_seats_passed, recover_initial_dispatch, spawn_one_seat};
use outcome::print_seat;

#[derive(Debug, Clone)]
pub struct ReviewArgs {
    pub repo: PathBuf,
    pub head: String,
    pub base: String,
    /// The last verdict's head when requesting another round.
    pub previous_head: Option<String>,
    /// The primary item: the first `--item`, kept as the card's compatibility `item`.
    pub item: Option<String>,
    /// Every `--item` of a landed part, validated and deduplicated in input order.
    pub items: Vec<String>,
    /// Additional reviewer families excluded from every pass of this review.
    pub excluded_families: Vec<String>,
    pub focus: Option<PathBuf>,
    pub approval: Option<PathBuf>,
    pub state: Option<PathBuf>,
    pub wait_s: u64,
    pub no_fetch: bool,
    pub dry_run: bool,
    pub seats: bool,
    pub writer_checkout: bool,
}

pub(crate) const DEFAULT_WAIT_SECONDS: u64 = 2700;

impl ReviewArgs {
    /// Advisory seats report a verdict without issuing a landing approval.
    pub(crate) fn advisory(&self) -> bool {
        self.seats && self.items.is_empty() && self.approval.is_none()
    }
}

#[derive(Debug, Clone)]
pub struct SeatOutcome {
    pub index: usize,
    pub total: usize,
    pub run_id: String,
    pub status: String,
    pub host: Option<String>,
    pub reason: Option<String>,
    pub exit_code: i64,
    pub leg: String,
    pub reviewer: Option<String>,
    pub family: String,
    pub harness: String,
    pub files_read: Option<String>,
    pub verdict: Option<SeatVerdict>,
    pub test_gaming: TestGaming,
    pub paths_summary: String,
    pub passed: bool,
    considered_legs: Vec<String>,
    transport_interrupted: bool,
    transport_retries: usize,
}

/// The items of one landed part: the whole list is refused before any route or spawn when it
/// holds more than the batch maximum or one malformed key, so a seat never names part of a part.
pub(crate) fn part_items(items: Vec<String>) -> Result<Vec<String>, String> {
    use pg_worker_core::run::record::{valid_item_key, MAX_ITEM_KEYS};
    if items.len() > MAX_ITEM_KEYS {
        return Err(format!(
            "refused: {} --item values exceed the maximum of {MAX_ITEM_KEYS}",
            items.len()
        ));
    }
    if let Some(bad) = items.iter().find(|key| !valid_item_key(key)) {
        return Err(format!("refused: invalid --item key {bad:?}"));
    }
    let mut members: Vec<String> = Vec::with_capacity(items.len());
    for key in items {
        if !members.contains(&key) {
            members.push(key);
        }
    }
    Ok(members)
}

/// Run the shared spawner CLI with the repository's Python package when available.
pub(crate) fn spawner_command(repo_root: &Path) -> Command {
    if let Ok(custom) = std::env::var("PLANGRAPH_SPAWNER_CMD") {
        let mut parts = custom.split_whitespace();
        if let Some(bin) = parts.next() {
            let mut cmd = Command::new(bin);
            for arg in parts {
                cmd.arg(arg);
            }
            return cmd;
        }
    }
    let mut cmd = review_python(repo_root);
    cmd.args(["-m", "plangraph.spawner.cli"]);
    cmd
}

pub(crate) fn resolve_state_dir(cli_state: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = cli_state {
        return Some(p.to_path_buf());
    }
    if let Ok(p) = std::env::var("PLANGRAPH_STATE_DIR") {
        if !p.trim().is_empty() {
            return Some(PathBuf::from(p));
        }
    }
    if let Ok(xdg) = std::env::var("XDG_STATE_HOME") {
        if !xdg.trim().is_empty() {
            return Some(PathBuf::from(xdg).join("plangraph"));
        }
    }
    std::env::var("HOME")
        .ok()
        .filter(|h| !h.trim().is_empty())
        .map(|h| PathBuf::from(h).join(".local/state/plangraph"))
}

fn make_card(
    repo_root: &Path,
    base_sha: &str,
    head_sha: &str,
    items: &[String],
    paths: Option<&[String]>,
) -> Value {
    let item = items.first().map(String::as_str);
    let short_head = &head_sha[..head_sha.len().min(8)];
    let mut diff_ref = json!({
        "repo": repo_root.display().to_string(),
        "base": base_sha,
        "head": head_sha,
    });
    if let Some(p) = paths {
        diff_ref["paths"] = json!(p);
    }
    let mut card = json!({
        "id": item.map(str::to_owned).unwrap_or_else(|| format!("REVIEW-{short_head}")),
        "title": format!("Review {short_head}"),
        "estimate_tokens": 20000,
        "diff_ref": diff_ref,
    });
    if let Some(key) = item {
        card["item"] = json!(key);
    }
    // A part with several items names all of them, so its seat counts for every landed key.
    if items.len() > 1 {
        card["item_keys"] = json!(items);
    }
    card
}

/// A leg that builds and tests (agy, claude, codex) needs a checkout of the head, and its
/// cargo and pytest runs must not load the host that runs the review. The card asks the
/// spawner for a review workspace: it picks a worker host by free RAM and disk, cuts the
/// checkout there, and records the placement (the review host only as the logged last resort).
pub(crate) fn place_on_worker_host(card: &mut Value) {
    card["review_workspace"] = json!(true);
    card["repository_review_required"] = json!(true);
}

/// Honor the routed tool mode, with the legacy inline default for older OpenCode routes.
fn uses_inline_diff(leg: &Value) -> bool {
    match leg["tool_mode"].as_str() {
        Some("prompt-only" | "inline-only") => true,
        Some(_) => false,
        None => leg["harness"] == "opencode",
    }
}

fn build_base_prompt(
    base_sha: &str,
    head_sha: &str,
    items: &[String],
    focus_text: Option<&str>,
    group: Option<&WriterGroup>,
) -> String {
    let mut lines = vec![
        format!("Review the changes in {base_sha}..{head_sha} carefully for correctness, regressions, and test integrity."),
    ];
    if let Some(group) = group {
        lines.push(format!(
            "You are the seat for the commits written by {}: {}. Your family differs from theirs; judge the whole range for regressions, and report the findings in these commits.",
            group.families.join("+"),
            group.commits.join(" ")
        ));
    }
    match items {
        [] => {}
        [key] => lines.push(format!("Plan item: {key}")),
        keys => lines.push(format!("Plan items: {}", keys.join(" "))),
    }
    if let Some(focus) = focus_text {
        let trimmed = focus.trim();
        if !trimmed.is_empty() {
            lines.push(String::new());
            lines.push("Review focus and done criteria:".to_owned());
            lines.push(trimmed.to_owned());
        }
    }
    lines.push(String::new());
    lines.push("List the repository paths you opened on a FILES READ: line.".to_owned());
    lines.push(format!(
        "End your reply with these three exact trailing lines (substituting yes if tests are gamed and REQUEST_CHANGES if fixes are needed):\nHEAD: {head_sha}\nTEST-GAMING: no\nVERDICT: PASS"
    ));
    lines.join("\n")
}

fn run_route(
    repo_root: &Path,
    state_dir: Option<&Path>,
    card_path: &Path,
    families: &[String],
) -> Result<Value, String> {
    let mut cmd = spawner_command(repo_root);
    if let Some(st) = state_dir {
        cmd.arg("--state").arg(st);
    }
    cmd.args(["route", "--card", &format!("@{}", card_path.display())]);
    cmd.args(["--role", "review"]);
    for fam in families {
        cmd.args(["--exclude-family", fam]);
    }
    cmd.arg("--json");
    let out = cmd
        .output()
        .map_err(|e| format!("failed to run spawner route: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        return Err(format!(
            "spawner route failed ({}): {}",
            out.status.code().unwrap_or(1),
            if err.is_empty() { stdout } else { err }
        ));
    }
    serde_json::from_slice::<Value>(&out.stdout)
        .map_err(|e| format!("invalid JSON from spawner route: {e}"))
}

pub use crate::review_join::format_approval;

/// Extend the inferred writer-family exclusions without changing approval attribution.
fn family_exclusions(writers: &[String], additional: &[String]) -> Vec<String> {
    let mut exclusions = writers.to_vec();
    for family in additional {
        if !exclusions.contains(family) {
            exclusions.push(family.clone());
        }
    }
    exclusions
}

/// One review pass: route and spawn seats outside the writer and caller exclusions.
/// `group` names the commits this pass covers when the range has several writer families.
fn review_group(
    args: &ReviewArgs,
    resolved: &ResolvedRange,
    state_dir: Option<&Path>,
    work: &Path,
    focus_text: Option<&str>,
    (writers, group): (&[String], Option<&WriterGroup>),
    reserve: &mut dyn FnMut() -> Result<(), String>,
) -> Result<Vec<SeatOutcome>, String> {
    let exclusions = family_exclusions(writers, &args.excluded_families);
    let families = exclusions.as_slice();
    let mut base_card = make_card(
        &resolved.repo_root,
        &resolved.base_sha,
        &resolved.head_sha,
        &args.items,
        None,
    );
    if args.seats {
        base_card["required_review_pair"] = json!(true);
    }
    let route_card_path = work.join("route-card.json");
    fs::write(
        &route_card_path,
        serde_json::to_string_pretty(&base_card).map_err(|e| format!("serialize card: {e}"))?,
    )
    .map_err(|e| format!("write route card: {e}"))?;

    let supervisor_route = if std::env::var_os("PLANGRAPH_SPAWNER_CMD").is_none()
        && pg_worker_core::muse::executable().is_some()
        && pg_worker_core::env_check::has_cli("pg-spawnd")
    {
        pg_worker_core::review_split::supervisor_review_route(&base_card, families).unwrap_or_else(
            |error| {
                eprintln!("review: supervisor route unavailable: {error}");
                None
            },
        )
    } else {
        None
    };
    let supervisor_selected = supervisor_route.is_some();
    let route_json = match supervisor_route {
        Some(route) => route,
        None => run_route(&resolved.source_root, state_dir, &route_card_path, families)?,
    };
    let first_leg = route_json
        .get("first_leg")
        .filter(|v| !v.is_null())
        .or_else(|| {
            route_json
                .get("legs")
                .and_then(|l| l.get(0))
                .filter(|v| !v.is_null())
        })
        .cloned()
        .ok_or_else(|| "refused: spawner route returned no eligible review legs".to_owned())?;

    let base_prompt = build_base_prompt(
        &resolved.base_sha,
        &resolved.head_sha,
        &args.items,
        focus_text,
        group,
    );
    let measured = measure_diff_files(&resolved.repo_root, &resolved.base_sha, &resolved.head_sha)?;
    let tool_mode = first_leg["tool_mode"].as_str();
    let harness = first_leg["harness"].as_str();
    let mandatory_inline = uses_inline_diff(&first_leg);
    let check_split = mandatory_inline || (tool_mode.is_none() && harness.is_none());

    let groups: Vec<Vec<String>> = if check_split {
        plan_groups_from_measured(measured, &first_leg, &base_prompt, mandatory_inline)
            .map_err(|reason| format!("refused: {reason}"))?
    } else {
        vec![Vec::new()]
    };

    let route_legs = route_json["legs"].as_array().map_or(&[][..], Vec::as_slice);
    let first_leg_id = first_leg["id"].as_str();
    let native = supervisor_selected
        && if args.seats {
            route_json["review_seats"].as_array().is_some_and(|seats| {
                seats.len() == 2 && seats.iter().any(|leg| leg["harness"] == "muse")
            })
        } else {
            first_leg["harness"] == "muse"
        };
    let total = groups.len();
    reserve()?;
    let mut outcomes: Vec<SeatOutcome> = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(total);
        for (idx, group_paths) in groups.iter().enumerate() {
            let slot = idx + 1;
            let (mut card, prompt) = if total > 1 {
                (
                    make_card(
                        &resolved.repo_root,
                        &resolved.base_sha,
                        &resolved.head_sha,
                        &args.items,
                        Some(group_paths),
                    ),
                    format!("{}{}", group_banner(slot, total, group_paths), base_prompt),
                )
            } else {
                (base_card.clone(), base_prompt.clone())
            };
            if args.seats {
                card["required_review_pair"] = json!(true);
            }
            if !mandatory_inline && !resolved.local_seats {
                place_on_worker_host(&mut card);
            }
            let state_ref = state_dir;
            let work_dir = work;
            let fams = families;
            let expected_head = resolved.head_sha.as_str();
            handles.push(scope.spawn(move || -> Result<Vec<SeatOutcome>, String> {
                let spawn = |card: &Value, alternate: Option<&str>| {
                    spawn_one_seat(
                        resolved,
                        state_ref,
                        work_dir,
                        slot,
                        total,
                        expected_head,
                        card,
                        &prompt,
                        fams,
                        group_paths,
                        args,
                        alternate,
                        alternate.map_or(native, |id| {
                            supervisor_selected
                                && route_legs
                                    .iter()
                                    .any(|leg| leg["id"] == id && leg["harness"] == "muse")
                        }),
                    )
                };
                let mut seats = spawn(&card, None)?;
                recover_initial_dispatch(args, &mut seats, route_legs, first_leg_id, |leg, id| {
                    let mut replacement_card = card.clone();
                    if uses_inline_diff(leg) {
                        if let Some(fields) = replacement_card.as_object_mut() {
                            fields.remove("review_workspace");
                            fields.remove("repository_review_required");
                        }
                    } else if !resolved.local_seats {
                        place_on_worker_host(&mut replacement_card);
                    }
                    let mut replacement = spawn(&replacement_card, Some(id))?;
                    if replacement.len() != 1 {
                        return Err(format!(
                            "replacement leg {id} returned {} seats",
                            replacement.len()
                        ));
                    }
                    Ok(replacement.remove(0))
                })?;
                Ok(seats)
            }));
        }
        let mut collected = Vec::with_capacity(total);
        for h in handles {
            match h.join() {
                Ok(res) => collected.push(res?),
                Err(_) => return Err("seat worker thread panicked".to_owned()),
            }
        }
        Ok::<Vec<Vec<SeatOutcome>>, String>(collected)
    })?
    .into_iter()
    .flatten()
    .collect();
    outcomes.sort_by_key(|o| o.index);
    Ok(outcomes)
}

/// Resolve the review range and supply an exact local checkout when the seats use one.
pub fn execute(args: &ReviewArgs) -> Result<i32, String> {
    with_review_range(args, |range| {
        execute_range(args, range, false, &mut || Ok(()))
    })
}

/// Review a queued landing candidate with the joined receipt consumed by the landing gate.
pub(crate) fn execute_counted(
    args: &ReviewArgs,
    reserve: &mut dyn FnMut() -> Result<(), String>,
) -> Result<i32, String> {
    with_review_range(args, |range| execute_range(args, range, true, reserve))
}

/// Route and evaluate seats against the resolved range.
fn execute_range(
    args: &ReviewArgs,
    resolved: &ResolvedRange,
    counted: bool,
    reserve: &mut dyn FnMut() -> Result<(), String>,
) -> Result<i32, String> {
    let groups = writer_groups(
        &resolved.source_root,
        &resolved.base_sha,
        &resolved.head_sha,
    )?;
    let families: Vec<String> = groups
        .iter()
        .flat_map(|g| g.families.iter().cloned())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let focus_text = if let Some(path) = &args.focus {
        Some(
            fs::read_to_string(path)
                .map_err(|e| format!("failed to read --focus {}: {e}", path.display()))?,
        )
    } else {
        None
    };

    if counted
        || pg_worker_core::review_split::needs_review_parts(
            &resolved.repo_root,
            &resolved.base_sha,
            &resolved.head_sha,
        )?
    {
        let card = make_card(
            &resolved.repo_root,
            &resolved.base_sha,
            &resolved.head_sha,
            &args.items,
            None,
        );
        let prompt = build_base_prompt(
            &resolved.base_sha,
            &resolved.head_sha,
            &args.items,
            focus_text.as_deref(),
            None,
        );
        let exclusions = family_exclusions(&families, &args.excluded_families);
        reserve()?;
        let group = pg_worker_core::review_split::dispatch_review_parts(
            &resolved.repo_root,
            card,
            &prompt,
            &exclusions,
            args.wait_s,
            args.dry_run,
        )?;
        return crate::review_join::write_approval(args, resolved, &families, &group);
    }

    let tmp = tempfile::tempdir().map_err(|e| format!("tempdir failed: {e}"))?;
    let state_dir = resolve_state_dir(args.state.as_deref())
        .map(std::path::absolute)
        .transpose()
        .map_err(|error| format!("review state directory: {error}"))?;
    let mut outcomes: Vec<SeatOutcome> = Vec::new();
    if groups.len() == 1 {
        outcomes = review_group(
            args,
            resolved,
            state_dir.as_deref(),
            tmp.path(),
            focus_text.as_deref(),
            (&families, None),
            reserve,
        )?;
    } else {
        // Several writer families: one pass per group, its seat from outside that group's families.
        for (n, group) in groups.iter().enumerate() {
            let dir = tmp.path().join(format!("group-{}", n + 1));
            fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
            outcomes.extend(review_group(
                args,
                resolved,
                state_dir.as_deref(),
                &dir,
                focus_text.as_deref(),
                (&group.families, Some(group)),
                reserve,
            )?);
        }
        let total = outcomes.len();
        for (n, seat) in outcomes.iter_mut().enumerate() {
            seat.index = n + 1;
            seat.total = total;
        }
    }

    outcomes.iter().for_each(print_seat);

    if args.dry_run {
        println!(
            "REVIEW head={} seats={} verdict=DRY_RUN approval=none",
            resolved.head_sha,
            outcomes.len()
        );
        return Ok(0);
    }

    let has_pending = outcomes
        .iter()
        .any(|seat| seat.verdict == Some(SeatVerdict::Pending));
    let has_failure = outcomes
        .iter()
        .any(|seat| !seat.passed && seat.verdict != Some(SeatVerdict::Pending));
    if has_pending && !has_failure {
        println!(
            "REVIEW head={} seats={} verdict=PENDING approval=none",
            resolved.head_sha,
            outcomes.len()
        );
        return Ok(3);
    }

    let all_pass = all_seats_passed(&outcomes);
    if all_pass && args.advisory() {
        println!(
            "REVIEW head={} verdict=PASS approval=none",
            resolved.head_sha
        );
        return Ok(0);
    }
    let approval_path = args.approval.clone().unwrap_or_else(|| {
        resolved
            .git_common_dir
            .join("reviews")
            .join(format!("approval-{}.txt", resolved.head_sha))
    });

    if all_pass {
        let body = format_approval(
            &resolved.base_sha,
            &resolved.head_sha,
            args.item.as_deref(),
            &families,
            &outcomes,
        );
        if let Some(parent) = approval_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create approval dir {}: {e}", parent.display()))?;
        }
        atomic::write(&approval_path, body.as_bytes())
            .map_err(|e| format!("failed to write approval {}: {e}", approval_path.display()))?;
        println!(
            "REVIEW head={} seats={} verdict=PASS approval={}",
            resolved.head_sha,
            outcomes.len(),
            approval_path.display()
        );
        Ok(0)
    } else {
        let verdict = if has_pending
            || outcomes.iter().any(|seat| {
                seat.verdict
                    .is_some_and(|verdict| verdict != SeatVerdict::Pending)
            }) {
            "REQUEST_CHANGES"
        } else {
            "NOREVIEW"
        };
        println!(
            "REVIEW head={} seats={} verdict={verdict} approval=none",
            resolved.head_sha,
            outcomes.len()
        );
        Ok(1)
    }
}

/// Route review execution, reporting, and attended artifact handoff.
pub fn run(args: &[String]) -> i32 {
    if let Some((flag, rest)) = args.split_first() {
        if flag == "--gate" {
            return gate::run(rest);
        }
        if matches!(flag.as_str(), "publish-seat" | "collect-fix") {
            return crate::review_handoff::run(flag, rest);
        }
        if flag == "--report" {
            return match part_report::run(rest) {
                Ok(()) => 0,
                Err(error) => {
                    eprintln!("plangraph review: {error}");
                    2
                }
            };
        }
    }
    if let [flag, rest @ ..] = args {
        if flag == "--finish-seat" {
            return match completion::finish(rest) {
                Ok(()) => 0,
                Err(error) => {
                    eprintln!("plangraph review: {error}");
                    2
                }
            };
        }
    }
    match parse_args(args) {
        Ok(None) => {
            println!("{}", usage());
            0
        }
        Ok(Some(parsed)) => match timed_review(&parsed) {
            Ok(code) => code,
            Err(err) => {
                eprintln!("plangraph review: {err}");
                2
            }
        },
        Err(err) => {
            eprintln!("plangraph review: {err}");
            2
        }
    }
}

fn timed_review(parsed: &ReviewArgs) -> Result<i32, String> {
    let started = chrono::Utc::now().timestamp_millis();
    let result = execute(parsed);
    if let (Ok(repo), Some(batch), true) = (
        std::env::var("PG_LANDING_REPO"),
        parsed.item.as_deref(),
        parsed.approval.is_some() && !parsed.dry_run,
    ) {
        let end = chrono::Utc::now().timestamp_millis().max(started);
        let body = json!({"action":"stage", "repo":repo, "batch_key":batch,
            "head":parsed.head, "stage":"delta_review", "attempt":started,
            "started_at_ms":started, "ended_at_ms":end});
        if crate::landing::deliver_from_env(body).is_err() {
            eprintln!("delta review timing pending keeper delivery");
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_prompt_names_its_commits_and_a_plain_prompt_does_not() {
        let group = WriterGroup {
            families: vec!["google".into()],
            commits: vec!["c1".into(), "c2".into()],
        };
        let named = build_base_prompt("base", "head", &[], None, Some(&group));
        assert!(
            named.contains("commits written by google: c1 c2"),
            "{named}"
        );
        let plain = build_base_prompt("base", "head", &[], None, None);
        assert!(!plain.contains("commits written by"), "{plain}");
    }
}
