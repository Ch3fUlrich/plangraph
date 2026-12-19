//! Native writer review routing delegates to the host spawner before opening a seat.
use super::Host;
use pg_worker_core::batch_steps::{ReviewRouteCause, ReviewRouteKind, ReviewRouteStage};
use serde_json::{json, Value};
use std::{
    path::Path,
    process::{Command, Output},
    time::Duration,
};

/// The default review transport uses the admitted interpreter and may use native dispatch.
pub(super) fn uses_default_review_cli(argv: &[String]) -> bool {
    std::env::var_os("PLANGRAPH_NATIVE_REVIEW_CLI").is_none()
        && argv
            .get(1..)
            .is_some_and(|args| args == ["-P", "-s", "-m", "plangraph.spawner.cli"])
}

/// Remaining wall-clock budget from the persisted review phase, including retries.
pub(crate) fn remaining(deadline: f64) -> Result<Duration, String> {
    let seconds = deadline - pg_worker_core::run::finalize::now();
    if seconds <= 0.0 {
        return Err("review_deadline: reviewer family coverage still outstanding".into());
    }
    Ok(Duration::from_secs_f64(seconds))
}

/// Bound a review transport call by the same deadline as the phase.
pub(crate) fn capture(command: &mut Command, deadline: f64) -> Result<Output, String> {
    pg_worker_core::host_command::capture(command, remaining(deadline)?).map_err(|error| {
        if error.kind() == std::io::ErrorKind::TimedOut {
            "review_deadline: reviewer family coverage still outstanding".into()
        } else {
            error.to_string()
        }
    })
}

/// Pin the head before invoking the shared alpha intake on the owning repository.
pub(super) fn alpha_command(host: &Host, head: &str) -> Result<Command, String> {
    let reference = format!("refs/plangraph/alpha-outbox/{head}");
    if host.merge_other.is_some() {
        host.mirror_merge_head(head, &reference)?;
    } else {
        host.git(&["update-ref", &reference, head])?;
    }
    let mut command = host.command("plangraph");
    command
        .args(["land-train", "alpha", "--repo"])
        .arg(&host.repo)
        .args(["--head", head, "--publish", "yes"]);
    Ok(command)
}

/// Start intake without inheriting the writer's command streams.
pub(super) fn detach_alpha(host: &Host, head: &str) -> Result<Value, String> {
    use std::{fs, process::Stdio};
    let mut command = alpha_command(host, head)?;
    host.prepare_reviews_directory()?;
    let path = host.reviews.join(format!("alpha-{head}.log"));
    pg_worker_core::run::record_io::atomic_write_private(&path, b"")
        .map_err(|error| error.to_string())?;
    let log = fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .map_err(|error| error.to_string())?;
    let stderr = log.try_clone().map_err(|error| error.to_string())?;
    command.stdin(Stdio::null()).stdout(log).stderr(stderr);
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    command.spawn().map_err(|error| error.to_string())?;
    Ok(json!({"writer":head,"state":"queued","log":path}))
}

/// Select native dispatch only when the supervisor returned a usable Muse route.
pub(super) fn selects_muse(preview: Option<&Value>, override_leg: Option<&str>) -> bool {
    preview.is_some_and(|route| match override_leg {
        Some(leg) => {
            route["error"].is_null()
                && crate::muse::leg()["id"] == leg
                && route["legs"]
                    .as_array()
                    .is_some_and(|legs| legs.iter().any(crate::muse::is_muse))
        }
        None => {
            route["error"].is_null()
                && route
                    .get("muse_pair_slots")
                    .unwrap_or(&route["review_seats"])
                    .as_array()
                    .is_some_and(|seats| seats.len() >= 2 && seats.iter().any(crate::muse::is_muse))
        }
    })
}

/// The read-only preview either permits dispatch or explains the unseated head.
pub(super) enum ReviewPreflight {
    Ready,
    Empty(Vec<Value>),
    Deferred(ReviewRouteCause),
}

/// Carry a cause over the native driver's existing review envelope.
pub(super) fn deferred(head: &str, cause: ReviewRouteCause) -> Value {
    json!({"status":crate::native_writer::REVIEW_DEFERRED,"head":head,"cause":cause,
        "explicit_refusal":true})
}

/// Read a structured refusal from the invoked command's stdout.
pub(super) fn refusal(payload: &Value, stage: ReviewRouteStage) -> Option<ReviewRouteCause> {
    let cause: ReviewRouteCause = serde_json::from_value(payload["cause"].clone()).ok()?;
    (payload["status"] == "review_route_refusal" && cause.stage == stage && cause.valid())
        .then_some(cause)
}

/// Preserve redacted transport diagnostics without deriving policy from them.
pub(super) fn infrastructure(
    stage: ReviewRouteStage,
    reason: &str,
    diagnostic: &str,
) -> ReviewRouteCause {
    let mut cause = ReviewRouteCause::new(ReviewRouteKind::RoutingInfrastructure, stage, reason);
    if !diagnostic.is_empty() {
        let diagnostic = pg_worker_core::redact::redact(diagnostic);
        cause
            .reasons
            .push(json!({"diagnostic":diagnostic.chars().take(400).collect::<String>()}));
    }
    cause
}

impl Host {
    /// Preview eligible seats without reserving one, preserving structured refusal data.
    pub(super) fn review_preflight(
        &self,
        mut command: Command,
        clone: &Path,
        card: &Value,
        families: &[String],
        deadline: f64,
    ) -> Result<ReviewPreflight, String> {
        let stage = ReviewRouteStage::RoutePreview;
        let defer = |reason, diagnostic: &str| {
            Ok(ReviewPreflight::Deferred(infrastructure(
                stage, reason, diagnostic,
            )))
        };
        command
            .args(&self.review_cli[1..])
            .arg("--state")
            .arg(&self.state)
            .args(["route", "--card", &card.to_string(), "--role", "review"])
            .args(
                families
                    .iter()
                    .flat_map(|family| ["--exclude-family", family]),
            )
            .arg("--json")
            .current_dir(clone);
        let preview_deadline = deadline.min(pg_worker_core::run::finalize::now() + 60.0);
        let output = match capture(&mut command, preview_deadline) {
            Ok(output) => output,
            Err(error) if preview_deadline == deadline && error.starts_with("review_deadline:") => {
                return Err(error);
            }
            Err(error) => return defer("route_preview_transport_failed", &error),
        };
        let plan = serde_json::from_slice::<Value>(&output.stdout);
        if let Ok(payload) = &plan {
            if let Some(cause) = refusal(payload, stage) {
                return Ok(ReviewPreflight::Deferred(cause));
            }
        }
        if !output.status.success() {
            return defer(
                "route_preview_command_failed",
                &format!(
                    "{}: {}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr)
                ),
            );
        }
        let mut plan = match plan {
            Ok(plan) if plan["legs"].is_array() => plan,
            Ok(_) => {
                return defer(
                    "route_preview_invalid_output",
                    "route preview did not report legs",
                )
            }
            Err(error) => return defer("route_preview_invalid_output", &error.to_string()),
        };
        if let Err(error) = crate::lab::guard_route(&self.lab, Some(&self.repo), &mut plan) {
            let mut cause =
                ReviewRouteCause::new(ReviewRouteKind::Policy, stage, "lab_route_denied");
            cause
                .reasons
                .push(json!({"diagnostic":error.into_error_data().message}));
            return Ok(ReviewPreflight::Deferred(cause));
        }
        let legs = plan["legs"].as_array().expect("validated route legs");
        if !legs.is_empty() || plan["placement"]["overflow_remote"] == true {
            return Ok(ReviewPreflight::Ready);
        }
        let Some(skipped) = plan["skipped"]
            .as_array()
            .filter(|reasons| !reasons.is_empty())
        else {
            return defer(
                "route_preview_invalid_output",
                "empty route has no per-leg causes",
            );
        };
        let Some(reset) = skipped.iter().find_map(quota_reset) else {
            return Ok(ReviewPreflight::Empty(skipped.clone()));
        };
        let mut cause =
            ReviewRouteCause::new(ReviewRouteKind::Quota, stage, "review_quota_limited");
        cause.reset_at = Some(reset);
        cause.reasons.clone_from(skipped);
        Ok(ReviewPreflight::Deferred(cause))
    }
}

/// Require both a planner limit reason and its structured reset evidence.
fn quota_reset(skip: &Value) -> Option<serde_json::Number> {
    let reason = skip["reason"].as_str()?;
    let limited = reason == "limited"
        || reason.starts_with("limited_until ")
        || reason.starts_with("quota_until ");
    let reset = skip["evidence"]["reset_at"].as_number()?;
    (limited && reset.as_f64().is_some_and(|epoch| epoch > 0.0)).then(|| reset.clone())
}
/// Optional card pin with the same audited reason bar as other explicit legs.
pub(super) fn review_override(card: &Value) -> Result<Option<(String, String)>, String> {
    let (leg, reason) = (&card["review_leg"], &card["review_override_reason"]);
    if leg.is_null() && reason.is_null() {
        return Ok(None);
    }
    let leg = leg
        .as_str()
        .filter(|leg| {
            leg.starts_with(|c: char| c.is_ascii_alphanumeric())
                && leg
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-._".contains(&c))
        })
        .ok_or("review_leg_invalid: expected a registered leg ID")?;
    let reason = reason
        .as_str()
        .map(str::trim)
        .filter(|reason| reason.chars().count() >= 10)
        .ok_or("review_leg_needs_reason: card.review_override_reason must contain at least 10 characters")?;
    Ok(Some((leg.into(), reason.into())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn muse_native_writer_requires_a_supervisor_route_and_honors_pins() {
        let muse = crate::muse::leg();
        let other = json!({"id":"other-leg","harness":"opencode","family":"subq"});
        let single = json!({"review_seats":[muse]});
        let native = json!({"review_seats":[muse,other],"legs":[muse,other]});
        let legacy = json!({"review_seats":[other]});
        assert!(selects_muse(Some(&native), None));
        assert!(!selects_muse(Some(&single), None));
        assert!(!selects_muse(Some(&legacy), None));
        assert!(!selects_muse(Some(&native), Some("other-leg")));
        assert!(!selects_muse(None, Some("muse-ember-1.1")));
        assert!(!selects_muse(Some(&legacy), Some("muse-ember-1.1")));
        assert!(selects_muse(Some(&native), Some("muse-ember-1.1")));
        let mut failed = native;
        failed["error"] = json!("verdict=MISSING second family");
        assert!(!selects_muse(Some(&failed), None));
        assert!(!selects_muse(Some(&failed), Some("muse-ember-1.1")));
    }
}
