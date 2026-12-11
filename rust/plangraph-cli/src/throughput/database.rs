use super::{runs::Inputs, Arrival, Hour, HOUR};
use rusqlite::{params, types::ValueRef, Connection, OpenFlags, TransactionBehavior};
use serde_json::{json, Map, Value};
use std::{collections::BTreeMap, path::PathBuf, time::Duration};

pub(super) struct Db(pub PathBuf);

/// A row of the lander's `landing` table, as far as the join needs it.
pub(super) struct Landing {
    pub sha: String,
    pub at: i64,
    pub parts: Option<usize>,
    pub mode: Option<String>,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS throughput_hourly (
    repo TEXT NOT NULL, bucket INTEGER NOT NULL, through INTEGER NOT NULL,
    commits INTEGER NOT NULL, items_closed INTEGER NOT NULL, PRIMARY KEY(repo,bucket)
);
CREATE TABLE IF NOT EXISTS throughput_daily (
    repo TEXT NOT NULL, day TEXT NOT NULL, observed_seconds INTEGER NOT NULL,
    commits INTEGER NOT NULL, items_closed INTEGER NOT NULL, PRIMARY KEY(repo,day)
);
CREATE TABLE IF NOT EXISTS throughput_item_landing (
    repo TEXT NOT NULL, item TEXT NOT NULL, landed INTEGER NOT NULL, PRIMARY KEY(repo,item)
);
CREATE TABLE IF NOT EXISTS throughput_writer_hourly (
    repo TEXT NOT NULL, bucket INTEGER NOT NULL, through INTEGER NOT NULL, host TEXT NOT NULL,
    running INTEGER NOT NULL, measured INTEGER NOT NULL, active INTEGER NOT NULL,
    PRIMARY KEY(repo,bucket,host)
);
CREATE TABLE IF NOT EXISTS throughput_quota_window (
    repo TEXT NOT NULL, bucket INTEGER NOT NULL, through INTEGER NOT NULL, provider TEXT NOT NULL,
    account TEXT NOT NULL, window TEXT NOT NULL, reset INTEGER, remaining REAL,
    PRIMARY KEY(repo,bucket,provider,account,window)
);
CREATE TABLE IF NOT EXISTS throughput_train_join (
    repo TEXT NOT NULL, landed_sha TEXT NOT NULL, PRIMARY KEY(repo,landed_sha)
);
CREATE TABLE IF NOT EXISTS throughput_accept_part (
    repo TEXT NOT NULL, head TEXT NOT NULL, sha TEXT NOT NULL, landed INTEGER NOT NULL,
    seconds INTEGER NOT NULL, model TEXT, tokens INTEGER, commits INTEGER NOT NULL,
    legacy INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(repo,head)
);";

pub(in crate::throughput) fn database_error(error: rusqlite::Error) -> String {
    format!("landing database: {error}")
}

pub(in crate::throughput) fn query(
    connection: &Connection,
    sql: &str,
    repo: &str,
) -> Result<Vec<Value>, String> {
    let mut statement = connection.prepare(sql).map_err(database_error)?;
    let names: Vec<_> = statement
        .column_names()
        .into_iter()
        .map(str::to_owned)
        .collect();
    let rows = statement
        .query_map([repo], |row| {
            let mut object = Map::new();
            for (index, name) in names.iter().enumerate() {
                let value = match row.get_ref(index)? {
                    ValueRef::Null => Value::Null,
                    ValueRef::Integer(value) => json!(value),
                    ValueRef::Real(value) => json!(value),
                    ValueRef::Text(_) => json!(row.get::<_, String>(index)?),
                    ValueRef::Blob(_) => {
                        return Err(rusqlite::Error::InvalidColumnType(
                            index,
                            name.clone(),
                            rusqlite::types::Type::Blob,
                        ))
                    }
                };
                object.insert(name.clone(), value);
            }
            Ok(Value::Object(object))
        })
        .map_err(database_error)?;
    rows.collect::<rusqlite::Result<_>>()
        .map_err(database_error)
}

pub(in crate::throughput) fn table_exists(
    connection: &Connection,
    name: &str,
) -> rusqlite::Result<bool> {
    connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
        [name],
        |row| row.get(0),
    )
}

/// The table a report reads acceptances from: the part table, else the first collector's table read as parts
/// (so a database not yet collected since the upgrade still reports its history), else nothing.
pub(in crate::throughput) fn check_landing_schema(connection: &Connection) -> Result<(), String> {
    let mut statement = connection
        .prepare("SELECT name FROM pragma_table_info('landing') WHERE pk > 0 ORDER BY pk")
        .map_err(database_error)?;
    let rows = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(database_error)?;
    let keys = rows
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(database_error)?;
    if keys != ["repo", "landed_sha"] {
        return Err("landing database must use the lander's (repo, landed_sha) schema".into());
    }
    Ok(())
}

impl Db {
    pub(in crate::throughput) fn open(&self, flags: OpenFlags) -> Result<Connection, String> {
        if !self.0.is_file() {
            return Err("landing database unavailable; initialize it through the lander".into());
        }
        let connection = Connection::open_with_flags(&self.0, flags).map_err(database_error)?;
        connection
            .busy_timeout(Duration::from_secs(30))
            .map_err(database_error)?;
        Ok(connection)
    }

    pub fn check_landing(&self) -> Result<(), String> {
        check_landing_schema(&self.open(OpenFlags::SQLITE_OPEN_READ_ONLY)?)
    }

    pub fn through(&self, repo: &str) -> Result<Option<i64>, String> {
        let connection = self.open(OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let exists = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='throughput_hourly')",
            [], |row| row.get::<_, bool>(0),
        ).map_err(database_error)?;
        if !exists {
            return Ok(None);
        }
        connection
            .query_row(
                "SELECT MAX(through) FROM throughput_hourly WHERE repo=?1",
                [repo],
                |row| row.get(0),
            )
            .map_err(database_error)
    }

    /// The landings the lander recorded for `repo`, oldest first: landed SHA, landing time and the number of
    /// parts the lander says the train held and its landing mode (`None` when the table has no `mode` column).
    pub fn landings(&self, repo: &str) -> Result<Vec<Landing>, String> {
        let connection = self.open(OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let has_mode: bool = connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('landing') WHERE name='mode')",
                [],
                |row| row.get(0),
            )
            .map_err(database_error)?;
        let mode = if has_mode { "mode" } else { "NULL" };
        let mut statement = connection
            .prepare(&format!(
                "SELECT landed_sha, unixepoch(landed_at) AS at, json_array_length(parts), {mode} FROM landing
                 WHERE repo=?1 AND unixepoch(landed_at) IS NOT NULL ORDER BY at, landed_sha"
            ))
            .map_err(database_error)?;
        let rows = statement
            .query_map([repo], |row| {
                Ok(Landing {
                    sha: row.get(0)?,
                    at: row.get(1)?,
                    parts: row.get(2)?,
                    mode: row.get(3)?,
                })
            })
            .map_err(database_error)?;
        rows.collect::<rusqlite::Result<_>>()
            .map_err(database_error)
    }

    pub fn store(
        &self,
        repo: &str,
        end: i64,
        hours: &BTreeMap<i64, Hour>,
        arrivals: &[Arrival],
        trains: &[Arrival],
        inputs: &Inputs,
    ) -> Result<(), String> {
        let first = hours.first_key_value().ok_or("no throughput hours")?.0;
        let mut connection = self.open(OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(database_error)?;
        check_landing_schema(&transaction)?;
        transaction.execute_batch(SCHEMA).map_err(database_error)?;
        Self::migrate_legacy(&transaction).map_err(database_error)?;
        Self::write_hours(&transaction, repo, end, hours, inputs).map_err(database_error)?;
        Self::write_arrivals(&transaction, repo, arrivals, trains, inputs)
            .map_err(database_error)?;
        transaction
            .execute(
                "INSERT INTO throughput_daily
            SELECT repo,date(bucket,'unixepoch'),SUM(through-bucket),SUM(commits),SUM(items_closed)
            FROM throughput_hourly WHERE repo=?1
            AND bucket BETWEEN (?2/86400)*86400 AND ((?3/86400)+1)*86400-1
            GROUP BY repo,date(bucket,'unixepoch')
            ON CONFLICT(repo,day) DO UPDATE SET observed_seconds=excluded.observed_seconds,
            commits=excluded.commits,items_closed=excluded.items_closed",
                params![repo, first, end - 1],
            )
            .map_err(database_error)?;
        transaction.commit().map_err(database_error)
    }

    /// Carry the samples of the first collector (one acceptance per landing, one percentage per provider) into
    /// the part and window tables; rows already there win, and the old tables are left as they are.
    fn migrate_legacy(connection: &Connection) -> rusqlite::Result<()> {
        // Once: a later collection of any window must not bring back a sample a verified part row has replaced.
        connection.execute_batch(
            "CREATE TABLE IF NOT EXISTS throughput_meta (key TEXT PRIMARY KEY NOT NULL);",
        )?;
        if connection.execute(
            "INSERT OR IGNORE INTO throughput_meta VALUES('legacy_migrated')",
            [],
        )? == 0
        {
            return Ok(());
        }
        if table_exists(connection, "throughput_accept")? {
            connection.execute_batch(
                "INSERT OR IGNORE INTO throughput_accept_part(repo,head,sha,landed,seconds,model,tokens,commits,legacy)
                 SELECT repo,sha,sha,landed,seconds,model,tokens,commits,1 FROM throughput_accept;",
            )?;
        }
        if table_exists(connection, "throughput_quota_hourly")? {
            connection.execute_batch(
                "INSERT OR IGNORE INTO throughput_quota_window(repo,bucket,through,provider,account,window,reset,remaining)
                 SELECT repo,bucket,through,provider,'','',NULL,remaining FROM throughput_quota_hourly;",
            )?;
        }
        Ok(())
    }

    fn write_hours(
        connection: &Connection,
        repo: &str,
        end: i64,
        hours: &BTreeMap<i64, Hour>,
        inputs: &Inputs,
    ) -> rusqlite::Result<()> {
        let mut hour = connection.prepare("INSERT INTO throughput_hourly VALUES(?1,?2,?3,?4,?5)
            ON CONFLICT(repo,bucket) DO UPDATE SET through=excluded.through, commits=excluded.commits,
            items_closed=excluded.items_closed WHERE excluded.through >= throughput_hourly.through")?;
        let mut writer = connection.prepare("INSERT INTO throughput_writer_hourly VALUES(?1,?2,?3,?4,?5,?6,?7)
            ON CONFLICT(repo,bucket,host) DO UPDATE SET through=excluded.through,running=excluded.running,
            measured=excluded.measured,active=excluded.active WHERE excluded.through >= throughput_writer_hourly.through")?;
        let mut quota = connection.prepare(
            "INSERT INTO throughput_quota_window VALUES(?1,?2,?3,?4,?5,?6,?7,?8)
            ON CONFLICT(repo,bucket,provider,account,window) DO UPDATE SET through=excluded.through,
            reset=excluded.reset,remaining=excluded.remaining
            WHERE excluded.through >= throughput_quota_window.through",
        )?;
        for (&bucket, value) in hours {
            let through = end.min(bucket + HOUR);
            hour.execute(params![
                repo,
                bucket,
                through,
                value.commits,
                value.items_closed
            ])?;
            for (host, time) in inputs.writer_time(bucket, through) {
                writer.execute(params![
                    repo,
                    bucket,
                    through,
                    host,
                    time.running,
                    time.measured,
                    time.active
                ])?;
            }
            for row in inputs.quota(through - 1) {
                quota.execute(params![
                    repo,
                    bucket,
                    through,
                    row.provider,
                    row.account,
                    row.window,
                    row.reset,
                    row.remaining
                ])?;
            }
        }
        Ok(())
    }

    fn write_arrivals(
        connection: &Connection,
        repo: &str,
        arrivals: &[Arrival],
        trains: &[Arrival],
        inputs: &Inputs,
    ) -> rusqlite::Result<()> {
        let mut landing = connection.prepare("INSERT INTO throughput_item_landing VALUES(?1,?2,?3)
            ON CONFLICT(repo,item) DO UPDATE SET landed=MIN(throughput_item_landing.landed,excluded.landed)")?;
        // A commit that arrives on its own never replaces the row of the train that carried its part.
        let mut arrival_row = connection.prepare(
            "INSERT INTO throughput_accept_part(repo,head,sha,landed,seconds,model,tokens,commits)
            VALUES(?1,?2,?3,?4,?5,?6,?7,?8)
            ON CONFLICT(repo,head) DO UPDATE SET sha=excluded.sha,landed=excluded.landed,
            seconds=excluded.seconds,model=excluded.model,tokens=excluded.tokens,commits=excluded.commits,legacy=0
            WHERE throughput_accept_part.legacy=1 OR
              (throughput_accept_part.sha=excluded.sha AND throughput_accept_part.landed=excluded.landed)",
        )?;
        let mut train_row = connection.prepare(
            "INSERT INTO throughput_accept_part(repo,head,sha,landed,seconds,model,tokens,commits)
            VALUES(?1,?2,?3,?4,?5,?6,?7,?8)
            ON CONFLICT(repo,head) DO UPDATE SET sha=excluded.sha,landed=excluded.landed,
            seconds=excluded.seconds,model=excluded.model,tokens=excluded.tokens,commits=excluded.commits,legacy=0",
        )?;
        // Verified part rows replace the legacy sample of the same landing: it counted that landing once.
        let mut joined =
            connection.prepare("INSERT OR IGNORE INTO throughput_train_join VALUES(?1,?2)")?;
        let mut retire = connection
            .prepare("DELETE FROM throughput_accept_part WHERE repo=?1 AND sha=?2 AND legacy=1")?;
        for arrival in arrivals {
            for item in &arrival.items {
                landing.execute(params![repo, item, arrival.at])?;
            }
        }
        for (set, row) in [(arrivals, &mut arrival_row), (trains, &mut train_row)] {
            for arrival in set {
                let parts = inputs.accepted_parts(arrival);
                if let Some(heads) = &arrival.part_heads {
                    // The history shows as many part heads as the lander recorded parts, or nothing is attributed.
                    if arrival.parts != Some(heads.len()) || heads.is_empty() {
                        continue;
                    }
                    // Complete only when every part head has its accepted review.
                    if parts.len() == heads.len() {
                        joined.execute(params![repo, arrival.sha])?;
                    }
                }
                for (head, accepted) in &parts {
                    row.execute(params![
                        repo,
                        head,
                        arrival.sha,
                        arrival.at,
                        accepted.seconds,
                        accepted.model,
                        accepted.tokens,
                        accepted.commits
                    ])?;
                }
                if !parts.is_empty() {
                    for (member, _) in &arrival.members {
                        retire.execute(params![repo, member])?;
                    }
                }
            }
        }
        Ok(())
    }
}
