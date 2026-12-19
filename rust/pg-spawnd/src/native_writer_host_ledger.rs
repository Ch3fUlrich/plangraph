//! Throughput accounting for terminal native writer attempts.
use super::{Host, WRITER_MODEL};
use serde_json::{json, Value};
use std::{
    fs,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

/// Bind the new ledger attempt to the previous head and the unread tail of the session log.
pub(super) fn resume_receipt(
    directory: &Path,
    prior: &Value,
    head: &Value,
) -> Result<Value, String> {
    let offset = match fs::metadata(directory.join("native.log")) {
        Ok(log) => log.len(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
        Err(error) => return Err(format!("native session log unavailable: {error}")),
    };
    Ok(json!({
        "head":head, "status":prior["status"], "started":prior["started"],
        "ended":prior["ended"], "exit_code":prior["exit_code"], "log_offset":offset
    }))
}

impl Host {
    /// Project the terminal attempt's attribution and measurements into the throughput ledger.
    pub(super) fn ledger_row(&self, record: &Value) -> Result<Value, String> {
        let directory = self
            .record_path
            .parent()
            .ok_or("record directory missing")?;
        let mut log = String::new();
        match fs::File::open(directory.join("native.log")) {
            Ok(mut file) => {
                let offset = record["resume_from"]["log_offset"].as_u64().unwrap_or(0);
                file.seek(SeekFrom::Start(offset))
                    .map_err(|e| e.to_string())?;
                file.read_to_string(&mut log).map_err(|e| e.to_string())?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.to_string()),
        }
        let item = record["item_key"].as_str();
        let mut lines = Value::Null;
        let mut done = item.map(|_| 0);
        if let Some((base, head)) = record["resume_from"]["head"]
            .as_str()
            .or_else(|| record["base_sha"].as_str())
            .zip(record["final_head"].as_str())
            .filter(|_| record["gitconfig_gate_failure"].is_null())
        {
            let numstat = |from| self.git(&["diff", "--numstat", from, head, "--"]);
            let stat = match self.clean_ledger_main(record, base, head) {
                Some(main) => numstat(main).or_else(|_| numstat(base)),
                None => numstat(base),
            }?;
            let mut total = 0u64;
            for line in stat.lines() {
                for count in line.split('\t').take(2) {
                    if count != "-" {
                        total = total
                            .checked_add(count.parse::<u64>().map_err(|e| e.to_string())?)
                            .ok_or("changed lines overflow")?;
                    }
                }
            }
            lines = json!(total);
            if record["exit_code"] == 0 {
                let trailers = self.git(&[
                    "log",
                    "--format=%(trailers:key=Plan-Item,valueonly)",
                    &format!("{base}..{head}"),
                    "--",
                ])?;
                done = item.map(|key| u64::from(trailers.lines().any(|line| line.trim() == key)));
            }
        }
        let wall = record["ended"]
            .as_f64()
            .zip(record["started"].as_f64())
            .filter(|(end, start)| end >= start)
            .map(|(end, start)| (end - start) / 60.0);
        let accepted = record["review"]["verdict"] == "ACCEPT";
        let mut row = json!({"schema_version":1,"kind":"writer","run_id":record["run_id"],
            "host":record["host"],"model":WRITER_MODEL,"effort":self.effort,
            "started":record["started"],"ended":record["ended"],"exit_code":record["exit_code"],
            "item_key":record["item_key"],"items_given":item.map(|_| 1),"items_done":done,
            "changed_lines":lines,"wall_minutes":wall,"tokens":crate::writer_ledger::tokens(&log)?,
            "review_rounds":record["review_rounds"],
            "high_held":accepted.then_some(0),"med_held":accepted.then_some(0)});
        if let Some(number) = record["resume_number"].as_u64() {
            row["resume_number"] = json!(number);
        }
        if let Some(parent) = record["parent_session"].as_str() {
            row["parent_session"] = json!(parent);
        }
        Ok(row)
    }
}
