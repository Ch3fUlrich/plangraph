//! Read-only summaries of throughput, landings and quota observations.
use super::database::{check_landing_schema, database_error, query, table_exists, Db};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};

fn accept_source(connection: &Connection) -> rusqlite::Result<&'static str> {
    Ok(if table_exists(connection, "throughput_accept_part")? {
        "throughput_accept_part"
    } else if table_exists(connection, "throughput_accept")? {
        "(SELECT repo,sha,sha AS head,landed,seconds,model,tokens,commits FROM throughput_accept)"
    } else {
        "(SELECT NULL AS repo,NULL AS sha,NULL AS head,0 AS landed,0 AS seconds,NULL AS model,NULL AS tokens,0 AS commits WHERE 0)"
    })
}

/// Landings with a proved join, using the legacy equality join before the first collection.
fn joined_source(connection: &Connection, accept: &str) -> rusqlite::Result<String> {
    Ok(if table_exists(connection, "throughput_train_join")? {
        "throughput_train_join".into()
    } else {
        format!("(SELECT repo,sha AS landed_sha FROM {accept})")
    })
}

/// As `accept_source`, for the quota samples.
fn quota_source(connection: &Connection) -> rusqlite::Result<&'static str> {
    Ok(if table_exists(connection, "throughput_quota_window")? {
        "throughput_quota_window"
    } else if table_exists(connection, "throughput_quota_hourly")? {
        "(SELECT repo,bucket,through,provider,'' AS account,'' AS window,NULL AS reset,remaining FROM throughput_quota_hourly)"
    } else {
        "(SELECT NULL AS repo,0 AS bucket,0 AS through,NULL AS provider,NULL AS account,NULL AS window,NULL AS reset,NULL AS remaining WHERE 0)"
    })
}

impl Db {
    /// Reports a consistent snapshot of the repository across all throughput tables.
    pub fn report(&self, repo: &str) -> Result<Value, String> {
        let mut connection = self.open(OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let transaction = connection.transaction().map_err(database_error)?;
        check_landing_schema(&transaction)?;
        let query = |sql: &str| query(&transaction, sql, repo);
        let accept = accept_source(&transaction).map_err(database_error)?;
        let quota_table = quota_source(&transaction).map_err(database_error)?;
        let joined = joined_source(&transaction, accept).map_err(database_error)?;
        // Verified samples are always reported; whether the train's parts are all there is told apart.
        let complete = format!(
            "EXISTS(SELECT 1 FROM {joined} j WHERE j.repo=l.repo AND j.landed_sha=l.landed_sha)"
        );
        let days = query(&format!("WITH train AS (
            SELECT date(landed_at) AS day, COUNT(*) AS trains, SUM(json_array_length(parts)) AS train_parts,
            SUM(CASE WHEN unixepoch(landed_at)>=unixepoch(build_started_at)
                THEN unixepoch(landed_at)-unixepoch(build_started_at) END) AS train_seconds
            FROM landing l WHERE repo=?1 AND EXISTS(SELECT 1 FROM throughput_hourly h
                WHERE h.repo=l.repo AND unixepoch(l.landed_at)>=h.bucket AND unixepoch(l.landed_at)<h.through)
            GROUP BY date(landed_at)
        ), accepted AS (
            SELECT date(landed,'unixepoch') AS day, COUNT(*) AS accept_samples, AVG(seconds) AS accept_to_main_seconds
            FROM {accept} WHERE repo=?1 GROUP BY date(landed,'unixepoch')
        ), items AS (
            SELECT date(landed,'unixepoch') AS day, COUNT(*) AS items_landed
            FROM throughput_item_landing WHERE repo=?1 GROUP BY date(landed,'unixepoch')
        ) SELECT d.day,observed_seconds,commits,items_closed,COALESCE(items_landed,0) AS items_landed,COALESCE(trains,0) AS trains,
            COALESCE(train_parts,0) AS train_parts,COALESCE(train_parts,0) AS batches_merged,train_seconds,COALESCE(accept_samples,0) AS accept_samples,accept_to_main_seconds
            FROM throughput_daily d LEFT JOIN train USING(day) LEFT JOIN accepted USING(day) LEFT JOIN items USING(day)
            WHERE repo=?1 ORDER BY d.day"))?;
        let writers = query(
            "SELECT date(bucket,'unixepoch') AS day,host,
            SUM(running) AS writer_running_seconds, SUM(measured) AS writer_measured_seconds,
            1.0*SUM(running)/NULLIF(SUM(through-bucket),0) AS mean_running_writers,
            1.0*SUM(active)/NULLIF(SUM(measured),0) AS writer_active_share
            FROM throughput_writer_hourly WHERE repo=?1 GROUP BY day,host ORDER BY day,host",
        )?;
        let models = query(&format!("SELECT date(landed,'unixepoch') AS day,model,SUM(tokens) AS tokens,
            SUM(commits) AS landed_commits, 1.0*SUM(tokens)/NULLIF(SUM(commits),0) AS tokens_per_landed_commit
            FROM {accept} WHERE repo=?1 AND tokens IS NOT NULL AND model IS NOT NULL
            GROUP BY day,model ORDER BY day,model"))?;
        let quota = query(&format!("SELECT date(bucket,'unixepoch') AS day,provider,account,window,
            MIN(remaining) AS quota_headroom_percent, strftime('%Y-%m-%dT%H:%M:%SZ',MAX(reset),'unixepoch') AS reset_at
            FROM {quota_table} WHERE repo=?1 GROUP BY day,provider,account,window
            ORDER BY day,provider,account,window"))?;
        let weeks = query("WITH latest AS (SELECT MAX(day) AS last FROM throughput_daily WHERE repo=?1),
            periods AS (SELECT d.*,CASE WHEN d.day>date(last,'-7 days') THEN 'current' ELSE 'previous' END AS week
            FROM throughput_daily d CROSS JOIN latest WHERE repo=?1 AND day>date(last,'-14 days'))
            SELECT week,COUNT(*) AS days,SUM(observed_seconds) AS observed_seconds,
            SUM(commits) AS commits,SUM(items_closed) AS items_closed,
            86400.0*SUM(commits)/NULLIF(SUM(observed_seconds),0) AS commits_per_observed_day
            FROM periods GROUP BY week ORDER BY week")?;
        // Columns the lander fills only when it knows them; a database without one reports it unknown.
        let optional = |name: &str| -> Result<String, String> {
            let present: bool = transaction
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM pragma_table_info('landing') WHERE name=?1)",
                    [name],
                    |row| row.get(0),
                )
                .map_err(database_error)?;
            Ok(if present {
                format!("l.{name}")
            } else {
                "NULL".into()
            })
        };
        let (reruns, left_out, fix_tasks) = (
            optional("ci_reruns")?,
            optional("left_out")?,
            optional("fix_tasks")?,
        );
        let red_main = optional("red_main")?;
        let in_window = "EXISTS(SELECT 1 FROM throughput_hourly h WHERE h.repo=l.repo
            AND unixepoch(l.landed_at)>=h.bucket AND unixepoch(l.landed_at)<h.through)";
        let build = "CASE WHEN unixepoch(l.landed_at)>=unixepoch(l.build_started_at)
            THEN unixepoch(l.landed_at)-unixepoch(l.build_started_at) END";
        let trains = query(&format!("SELECT l.train,l.landed_sha,l.landed_at,json_array_length(l.parts) AS parts,
            {build} AS build_seconds,
            1+{reruns} AS attempts, {reruns} AS ci_reruns, {left_out} AS drops, {fix_tasks} AS fix_tasks,
            {red_main} AS red_runs,
            1.0*({build})/60/NULLIF(json_array_length(l.parts),0) AS minutes_per_merged_batch,
            CASE WHEN COUNT(a.head)>0 OR {complete} THEN COUNT(a.head) END AS accepted_parts,
            CASE WHEN COUNT(a.head)>0 THEN AVG(a.seconds) END AS accept_to_main_seconds,
            {complete} AS parts_complete
            FROM landing l LEFT JOIN {accept} a ON a.repo=l.repo AND a.sha=l.landed_sha
            WHERE l.repo=?1 AND {in_window}
            GROUP BY l.train,l.landed_sha ORDER BY l.landed_at,l.landed_sha"))?;
        let hours = query("SELECT strftime('%Y-%m-%dT%H:00:00Z',h.bucket,'unixepoch') AS hour,h.commits,h.items_closed,
            (SELECT COUNT(*) FROM throughput_item_landing i WHERE i.repo=h.repo AND i.landed>=h.bucket
                AND i.landed<h.through) AS items_landed,
            (SELECT COALESCE(SUM(json_array_length(l.parts)),0) FROM landing l WHERE l.repo=h.repo
                AND unixepoch(l.landed_at)>=h.bucket AND unixepoch(l.landed_at)<h.through) AS batches_merged
            FROM throughput_hourly h WHERE h.repo=?1 ORDER BY h.bucket")?;
        let readiness = super::readiness::report(&transaction, repo)?;
        transaction.commit().map_err(database_error)?;
        Ok(
            json!({"days":days,"hours":hours,"trains":trains,"writers":writers,"models":models,"quota":quota,"week_over_week":weeks,"readiness":readiness}),
        )
    }
}
