//! Observe overdue retirements and operator orders that have yet to start.
use super::{Context, Observation};
use crate::keeper_events::Client;
use crate::oversight::finding::{Severity, Signal};
use chrono::{DateTime, Utc};
use pg_worker_core::retired::{self, Overdue};
use pg_worker_core::retired_orders::{self, Order};
use serde_json::{json, Value};
use std::{fs, path::Path};

pub(super) const ID: &str = "retirement.overdue";

/// Read tracked code and the keeper snapshot, then send distinct findings to attended-impl.
pub(super) fn evaluate(ctx: &Context<'_>) -> Result<Observation, String> {
    let repo = ctx
        .env
        .get("PG_ALPHA_REPO")
        .map_or(Path::new("."), Path::new);
    let time = DateTime::<Utc>::from_timestamp(ctx.now, 0).ok_or("invalid oversight clock")?;
    let mut signals: Vec<_> = retired::overdue(repo, "HEAD", time.date_naive())?
        .into_iter()
        .map(retired_signal)
        .collect();
    let blind = match ordered_work(ctx) {
        Ok(orders) => {
            signals.extend(orders);
            None
        }
        Err(error) => Some(error),
    };
    Ok(Observation {
        data: json!(signals.len()),
        signals,
        complete: blind.is_none(),
        blind,
    })
}

/// Consult operator authority independently of the source-code retirement counts.
fn ordered_work(ctx: &Context<'_>) -> Result<Vec<Signal>, String> {
    let decision_log = ctx
        .env
        .get("PG_OVERSIGHT_DECISIONS_LOG")
        .ok_or("PG_OVERSIGHT_DECISIONS_LOG required")?;
    let directions = fs::read_to_string(decision_log)
        .map_err(|error| format!("cannot read operator decision log: {}", error.kind()))?;
    let snapshot: Value = Client::new(ctx.env)?.get("v1/snapshot?open=1&blocks=items,activity")?;
    Ok(retired_orders::unstarted(&snapshot, &directions, ctx.now)?
        .into_iter()
        .map(order_signal)
        .collect())
}

fn retired_signal(row: Overdue) -> Signal {
    let count: usize = row.paths.values().sum();
    let mut signal = Signal::new(
        &format!("retired:{}", row.name),
        Severity::Warn,
        &format!(
            "{} ({}) has {count} retired match(es) after seven days",
            row.name, row.decision
        ),
    );
    signal.evidence = json!({"decision": row.decision, "paths": row.paths, "count": count});
    signal
}

fn order_signal(order: Order) -> Signal {
    let mut signal = Signal::new(
        &format!("ordered:{}", order.key),
        Severity::Warn,
        &format!(
            "{} has no running work 48 hours after operator decision {}",
            order.key, order.decision
        ),
    );
    signal.evidence =
        json!({"item": order.key, "decision": order.decision, "ordered_at": order.ordered_at});
    signal
}
