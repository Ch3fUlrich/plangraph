//! Write observations into the route catalog.
use super::Cell;
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OpenFlags};
use serde_json::Value;
use std::path::Path;

/// Open a writable catalog with the benchmark tables already initialized.
pub(super) fn open(path: &Path) -> Result<Connection, String> {
    let refuse = || {
        format!(
            "{}: not a route catalog; run catalog_db init-and-seed first",
            path.display()
        )
    };
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(|_| refuse())?;
    let tables: i64 = conn
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type = 'table'
             AND name IN ('catalog_benchmarks', 'catalog_benchmark_measurements')",
            [],
            |row| row.get(0),
        )
        .map_err(|_| refuse())?;
    if tables != 2 {
        return Err(refuse());
    }
    Ok(conn)
}

/// Write one observation keyed by cell and origin.
#[allow(clippy::too_many_arguments)]
pub(super) fn upsert(
    conn: &Connection,
    cell: &Cell,
    origin: &str,
    score: f64,
    score_se: Option<f64>,
    n_runs: Option<usize>,
    cost: Option<f64>,
    index_version: Option<&str>,
    source_url: Option<&str>,
    record: &Value,
    now: DateTime<Utc>,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO catalog_benchmark_measurements
            (model_id, effort, harness, score, score_se, n_runs, cost_per_task_usd,
             index_version, source_url, source_date, source_record, measured_at, origin)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        params![
            cell.model,
            cell.effort,
            cell.harness,
            score,
            score_se,
            n_runs.map(|n| n as i64),
            cost,
            index_version,
            source_url,
            now.date_naive().to_string(),
            record.to_string(),
            now.format("%Y-%m-%dT%H:%M:%SZ").to_string(),
            origin,
        ],
    )
    .map(drop)
}
