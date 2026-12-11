//! Live Keeper readiness observations and interval-valued waits in the landing database.
use super::{
    database::{database_error, table_exists, Db},
    read_input, Env,
};
use crate::keeper_events::Client;
use chrono::Utc;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

#[cfg(test)]
#[path = "readiness_tests.rs"]
mod tests;

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS throughput_readiness(
    repo TEXT NOT NULL, project TEXT NOT NULL,
    started_at INTEGER NOT NULL, observed_at INTEGER NOT NULL,
    previous_at INTEGER, event_cursor INTEGER NOT NULL, census TEXT, gap INTEGER NOT NULL,
    PRIMARY KEY(repo,project,observed_at)
);
CREATE TABLE IF NOT EXISTS throughput_ready_transition(
    repo TEXT NOT NULL, item TEXT NOT NULL, observed_at INTEGER NOT NULL,
    previous_at INTEGER NOT NULL, lower_at INTEGER NOT NULL, became_ready INTEGER NOT NULL,
    PRIMARY KEY(repo,item,observed_at)
)";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
enum Status {
    Blocked,
    Ready,
    Unknown,
}

#[derive(Debug, Deserialize, Serialize)]
struct Decisions {
    states: BTreeMap<String, Status>,
    inventory_unknown: bool,
}

impl Decisions {
    /// Decode the authoritative Keeper ready groups. Missing keys are blocked
    /// only when the untruncated project census has no stale inventory warning.
    fn parse(project: &str, payload: &Value) -> Result<Self, String> {
        let mut states = BTreeMap::new();
        for (group, status) in [
            ("items", Status::Ready),
            ("unknown", Status::Unknown),
            ("in_progress", Status::Blocked),
            ("needs_reconcile", Status::Blocked),
        ] {
            let rows = payload[group]
                .as_array()
                .ok_or("Keeper ready group absent")?;
            for row in rows {
                let key = row["key"]
                    .as_str()
                    .filter(|key| {
                        key.split_once(':')
                            .is_some_and(|(p, id)| p == project && !id.is_empty())
                    })
                    .ok_or("Keeper ready row has an invalid project key")?;
                if states.insert(key.to_owned(), status).is_some() {
                    return Err("Keeper repeated a key in its ready census".into());
                }
            }
        }
        let warnings = payload["warnings"]
            .as_array()
            .ok_or("Keeper ready warnings absent")?;
        let inventory_unknown = warnings.iter().any(|row| row["status"] != "refreshing");
        Ok(Self {
            states,
            inventory_unknown,
        })
    }

    /// Read one key from an untruncated census, preserving stale inventory as unknown.
    fn state(&self, key: &str) -> Status {
        self.states
            .get(key)
            .copied()
            .unwrap_or(if self.inventory_unknown {
                Status::Unknown
            } else {
                Status::Blocked
            })
    }
}

struct Observation {
    started: i64,
    observed: i64,
    cursor: u64,
    census: Option<Decisions>,
}

impl Observation {
    /// Judge whether two polls prove a transition. An incomplete census or
    /// multiple unobserved events can hide several intermediate states.
    fn follows(&self, previous: &Self) -> bool {
        previous.census.is_some()
            && self.census.is_some()
            && previous.started <= previous.observed
            && self.started <= self.observed
            && self.started >= previous.observed
            && self.started.saturating_sub(previous.observed) <= 180
            && (previous.cursor..=previous.cursor.saturating_add(1)).contains(&self.cursor)
    }
}

/// Append the observation and any proved transitions atomically.
fn save(
    db: &mut Connection,
    repo: &str,
    project: &str,
    value: &Observation,
) -> Result<bool, String> {
    let census = value
        .census
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|_| "cannot encode readiness census")?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(database_error)?;
    tx.execute_batch(SCHEMA).map_err(database_error)?;
    let prior = tx
        .query_row(
            "SELECT started_at, observed_at, event_cursor, census FROM throughput_readiness
         WHERE repo=?1 AND project=?2 ORDER BY observed_at DESC LIMIT 1",
            params![repo, project],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get::<_, Option<String>>(3)?,
                ))
            },
        )
        .optional()
        .map_err(database_error)?;
    let prior = prior
        .map(|(started, observed, cursor, raw)| {
            let census = raw
                .as_deref()
                .map(serde_json::from_str)
                .transpose()
                .map_err(|_| "invalid stored readiness census")?;
            Ok::<_, String>(Observation {
                started,
                observed,
                cursor,
                census,
            })
        })
        .transpose()?;
    let previous_at = prior.as_ref().map(|old| old.observed);
    if previous_at.is_some_and(|at| at >= value.observed) {
        return Ok(false);
    }
    let gap = prior
        .as_ref()
        .map_or(value.census.is_none(), |old| !value.follows(old));
    tx.execute(
        "INSERT INTO throughput_readiness VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
        params![
            repo,
            project,
            value.started,
            value.observed,
            previous_at,
            value.cursor,
            census,
            gap
        ],
    )
    .map_err(database_error)?;
    if let Some(prior) = prior.as_ref().filter(|_| !gap) {
        write_transitions(&tx, repo, prior, value).map_err(database_error)?;
    }
    tx.commit().map_err(database_error)?;
    Ok(true)
}

/// Retain both directions. Unknown states and gaps cannot prove a transition.
fn write_transitions(
    db: &Connection,
    repo: &str,
    prior: &Observation,
    value: &Observation,
) -> rusqlite::Result<()> {
    let (Some(before), Some(after)) = (&prior.census, &value.census) else {
        return Ok(());
    };
    let keys: BTreeSet<_> = before.states.keys().chain(after.states.keys()).collect();
    let mut insert =
        db.prepare("INSERT INTO throughput_ready_transition VALUES (?1,?2,?3,?4,?5,?6)")?;
    for key in keys {
        let became_ready = match (before.state(key), after.state(key)) {
            (Status::Blocked, Status::Ready) => true,
            (Status::Ready, Status::Blocked) => false,
            _ => continue,
        };
        insert.execute(params![
            repo,
            key,
            value.observed,
            prior.observed,
            prior.started,
            became_ready
        ])?;
    }
    Ok(())
}

/// Read the last cursor, bootstrapping once from the published Keeper snapshot.
fn cursor(db: &Connection, repo: &str, project: &str, snapshot: &Path) -> Result<u64, String> {
    if table_exists(db, "throughput_readiness").map_err(database_error)? {
        if let Some(cursor) = db.query_row(
            "SELECT event_cursor FROM throughput_readiness WHERE repo=?1 AND project=?2 ORDER BY observed_at DESC LIMIT 1",
            params![repo, project], |row| row.get(0),
        ).optional().map_err(database_error)? {
            return Ok(cursor);
        }
    }
    read_input(snapshot)?["head_seq"]
        .as_u64()
        .ok_or("Keeper snapshot lacks an event cursor".into())
}

/// Sample the live Keeper predicate outside SQLite writes, then persist its
/// observation window. A cursor page that moves during the read is ambiguous.
pub(super) fn observe(
    db: &Db,
    env: &Env,
    repo: &str,
    project: &str,
    snapshot: &Path,
) -> Result<Value, String> {
    if project.is_empty()
        || !project
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return Err("invalid Keeper project for readiness sampling".into());
    }
    let _lock = crate::atomic::lock(&db.0.with_extension("ready"))
        .map_err(|_| "cannot lock readiness sampling")?;
    let mut connection = db.open(OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    let mut seq = cursor(&connection, repo, project, snapshot)?;
    let client = Client::new(env)?;
    let started = Utc::now().timestamp();
    let read = (|| {
        let events = client
            .events(seq, 500)
            .map_err(|_| "Keeper event read failed")?;
        seq = events.next_cursor;
        if events.more {
            return Err("Keeper event backlog");
        }
        let payload: Value = client
            .get(&format!(
                "v1/ready?fmt=json&all=1&agent=1&include_merged=1&project={project}"
            ))
            .map_err(|_| "Keeper ready read failed")?;
        if client
            .events(seq, 1)
            .map_err(|_| "Keeper cursor check failed")?
            .next_cursor
            != seq
        {
            return Err("Keeper event cursor moved during the ready read");
        }
        Decisions::parse(project, &payload).map_err(|_| "Keeper ready census is invalid")
    })();
    let reason = read.as_ref().err().copied();
    let value = Observation {
        started,
        observed: Utc::now().timestamp(),
        cursor: seq,
        census: read.ok(),
    };
    let written = save(&mut connection, repo, project, &value)?;
    Ok(
        json!({"project":project,"observed_at":value.observed,"event_cursor":seq,"written":written,"gap":reason}),
    )
}

#[derive(Default)]
struct Waits {
    lower: Vec<i64>,
    upper: Vec<i64>,
    eligible: usize,
}

impl Waits {
    /// Add a landing whose readiness time is bounded by two live observations.
    fn add(&mut self, landed: i64, (left, right): (i64, i64)) {
        self.lower.push(landed - right);
        self.upper.push(landed - left);
    }

    /// Summarize coverage and the median of each endpoint independently.
    fn summary(mut self) -> Value {
        fn median(samples: &mut [i64]) -> Option<f64> {
            samples.sort_unstable();
            let len = samples.len();
            (len > 0).then(|| (samples[(len - 1) / 2] as f64 + samples[len / 2] as f64) / 2.0)
        }
        let covered = self.lower.len();
        json!({"eligible":self.eligible,"covered":covered,"unknown":self.eligible-covered,
            "median_lower_seconds":median(&mut self.lower),"median_upper_seconds":median(&mut self.upper)})
    }
}

/// Join bracketed ready episodes to first landings, with explicit missing coverage.
pub(super) fn report(db: &Connection, repo: &str) -> Result<Value, String> {
    let has_landings = table_exists(db, "throughput_item_landing").map_err(database_error)?;
    let mut waits = Waits::default();
    if has_landings {
        waits.eligible = db
            .query_row(
                "SELECT COUNT(*) FROM throughput_item_landing WHERE repo=?1",
                [repo],
                |row| row.get(0),
            )
            .map_err(database_error)?;
    }
    if !table_exists(db, "throughput_readiness").map_err(database_error)? {
        return Ok(json!({"observations":0,"observation_gaps":0,
            "blocked_to_ready":0,"ready_to_blocked":0,"wait":waits.summary()}));
    }
    let (observations, gaps): (u64, u64) = db.query_row(
        "SELECT COUNT(*), COUNT(CASE WHEN gap THEN 1 END) FROM throughput_readiness WHERE repo=?1",
        [repo], |row| Ok((row.get(0)?, row.get(1)?)),
    ).map_err(database_error)?;
    let (to_ready, from_ready): (u64, u64) = db.query_row(
        "SELECT COUNT(CASE WHEN became_ready THEN 1 END), COUNT(CASE WHEN NOT became_ready THEN 1 END)
         FROM throughput_ready_transition WHERE repo=?1",
        [repo], |row| Ok((row.get(0)?, row.get(1)?)),
    ).map_err(database_error)?;
    if has_landings {
        let mut query = db
            .prepare(
                "WITH matched AS (
                SELECT l.landed, t.lower_at, t.observed_at,
                       ROW_NUMBER() OVER (PARTITION BY l.item ORDER BY t.observed_at) AS episode
                FROM throughput_item_landing l JOIN throughput_ready_transition t USING(repo,item)
                WHERE l.repo=?1 AND t.became_ready AND t.observed_at <= l.landed
             ) SELECT landed,lower_at,observed_at FROM matched WHERE episode=1",
            )
            .map_err(database_error)?;
        let rows = query
            .query_map([repo], |row| Ok((row.get(0)?, (row.get(1)?, row.get(2)?))))
            .map_err(database_error)?;
        for row in rows {
            let (landed, bounds) = row.map_err(database_error)?;
            waits.add(landed, bounds);
        }
    }
    Ok(json!({"observations":observations,"observation_gaps":gaps,
        "blocked_to_ready":to_ready,"ready_to_blocked":from_ready,"wait":waits.summary()}))
}
