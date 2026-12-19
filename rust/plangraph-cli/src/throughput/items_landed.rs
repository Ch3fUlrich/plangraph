//! Read one complete rolling day from the existing landed-item ledger for operational oversight.
use super::{
    database::{database_error, Db},
    database_path, Env, HOUR,
};
use rusqlite::{params, OpenFlags};
use std::{ops::Range, path::Path};

/// Return the latest complete 24-hour sample and its distinct keeper keys.
pub fn items_landed(
    home: &Path,
    env: &Env,
    repo: &str,
    now: i64,
) -> Result<(Range<i64>, Vec<String>), String> {
    let db = Db(database_path(home, env));
    let mut connection = db.open(OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let tx = connection.transaction().map_err(database_error)?;
    let end = tx
        .query_row(
            "SELECT MAX(through) FROM throughput_hourly WHERE repo=?1 AND through<=?2",
            params![repo, now],
            |row| row.get::<_, Option<i64>>(0),
        )
        .map_err(database_error)?
        .filter(|end| now - end <= 2 * HOUR)
        .ok_or("landed-item telemetry is missing or stale")?;
    let start = end - 24 * HOUR;
    let covered = tx
        .query_row(
            "SELECT COALESCE(SUM(MIN(through,?3)-MAX(bucket,?2)),0)
         FROM throughput_hourly WHERE repo=?1 AND bucket<?3 AND through>?2",
            params![repo, start, end],
            |row| row.get::<_, i64>(0),
        )
        .map_err(database_error)?;
    if covered != 24 * HOUR {
        return Err("landed-item telemetry does not cover the full CI window".into());
    }
    let mut statement = tx.prepare(
        "SELECT item FROM throughput_item_landing WHERE repo=?1 AND landed>=?2 AND landed<?3 ORDER BY item",
    ).map_err(database_error)?;
    let keys = statement
        .query_map(params![repo, start, end], |row| row.get(0))
        .map_err(database_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(database_error)?;
    Ok((start..end, keys))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reader selects the latest covered day, with a half-open item window.
    #[test]
    fn item_window_requires_fresh_contiguous_hourly_samples() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("landing.sqlite3");
        let env = [("PLANGRAPH_LANDING_DB".into(), path.display().to_string())].into();
        let repo = "fixture/example";
        let connection = rusqlite::Connection::open(path).unwrap();
        connection
            .execute_batch(super::super::database::SCHEMA)
            .unwrap();
        let start = 8 * HOUR;
        let end = start + 24 * HOUR;
        for hour in -1..24 {
            let bucket = start + hour * HOUR;
            connection
                .execute(
                    "INSERT INTO throughput_hourly VALUES (?1,?2,?3,0,0)",
                    params![repo, bucket, bucket + HOUR],
                )
                .unwrap();
        }
        for (item, landed) in [
            ("before", start - 1),
            ("first", start),
            ("last", end - 1),
            ("after", end),
        ] {
            connection
                .execute(
                    "INSERT INTO throughput_item_landing VALUES (?1,?2,?3)",
                    params![repo, item, landed],
                )
                .unwrap();
        }
        assert_eq!(
            items_landed(home.path(), &env, repo, end + HOUR).unwrap(),
            (start..end, vec!["first".into(), "last".into()])
        );
        assert_eq!(
            items_landed(home.path(), &env, repo, end + 2 * HOUR + 1).unwrap_err(),
            "landed-item telemetry is missing or stale"
        );
        connection
            .execute(
                "DELETE FROM throughput_hourly WHERE repo=?1 AND bucket=?2",
                params![repo, start + 5 * HOUR],
            )
            .unwrap();
        assert_eq!(
            items_landed(home.path(), &env, repo, end).unwrap_err(),
            "landed-item telemetry does not cover the full CI window"
        );
    }
}
