//! Call the native refresh and transactional close through the authenticated Keeper endpoint.
use super::{deployment_text, part_text, Env, SlowKeeper, Transport};
use serde_json::{json, Value};
use std::{collections::BTreeMap, fmt::Write as _};

/// Send a scoped request, or explicitly rebuild the full index and seed its cursors.
pub(super) fn run(env: &Env, args: &[String]) -> i32 {
    let mut apply = true;
    let mut full = false;
    let mut since = BTreeMap::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--dry-run" if apply => apply = false,
            "--full" if !full => full = true,
            "--since" => {
                let Some((repo, cursor)) = args.next().and_then(|entry| entry.split_once('='))
                else {
                    return usage();
                };
                if repo.is_empty() || since.insert(repo, cursor).is_some() {
                    return usage();
                }
            }
            _ => return usage(),
        }
    }
    if (apply || full) && !since.is_empty() {
        return usage();
    }
    let seats = match super::require_seats(env) {
        Ok(seats) => seats,
        Err(error) => {
            eprintln!("merge-close: {error}");
            return 2;
        }
    };
    let request =
        json!({"refresh": {"full": full, "apply": apply, "since": since, "require_seats": seats}});
    let keeper = SlowKeeper {
        env,
        max_time_secs: if full { 1800 } else { 360 },
    };
    let report = keeper.call("close_merged_auto", Some(request));
    match report {
        Ok(report) if report["scan"] == "ready" => {
            print!("{}", render(&report, apply));
            0
        }
        Ok(report) => {
            eprintln!(
                "merge-close: {}",
                super::refresh::refresh_error("keeper-scope", &report)
            );
            1
        }
        Err(error) => {
            eprintln!("merge-close: {error}");
            1
        }
    }
}

/// Render the completed scan and its close results for the scheduled journal.
fn render(report: &Value, apply: bool) -> String {
    if !apply {
        return format!("{report}\n");
    }
    let mut lines = String::new();
    if let Some(elapsed) = report["elapsed_seconds"].as_f64() {
        let _ = writeln!(
            lines,
            "refresh_ready\tstep=close\telapsed_seconds={elapsed:.3}\tbudget_seconds={}",
            report["budget_seconds"]
        );
    }
    for key in report["closed"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        let _ = writeln!(lines, "closed\t{key}");
    }
    for row in report["parts"].as_array().into_iter().flatten() {
        part_text(&mut lines, row);
    }
    for row in report["listed"].as_array().into_iter().flatten() {
        let _ = writeln!(
            lines,
            "listed\t{}\t{}",
            row["key"].as_str().unwrap_or("?"),
            row["reason"].as_str().unwrap_or("?")
        );
    }
    if let Some(rows) = report["deployment_pending"].as_array() {
        for row in rows {
            deployment_text(&mut lines, row);
        }
        let _ = writeln!(lines, "merged-not-live\t{}", rows.len());
    }
    for (repo, error) in report["scan_errors"].as_object().into_iter().flatten() {
        let _ = writeln!(
            lines,
            "scan-error\t{repo}\t{}",
            error.as_str().unwrap_or("?")
        );
    }
    let _ = writeln!(lines, "merged-not-done\t{}", report["merged_not_done"]);
    lines
}

fn usage() -> i32 {
    eprintln!(
        "usage: plangraph merge-close --keeper-scope [--full] [--dry-run [--since REPO=COMMIT]]"
    );
    2
}

#[cfg(test)]
mod tests {
    /// The scheduled journal reports the scan budget alongside partial deliveries.
    #[test]
    fn scheduled_apply_reports_partial_deliveries() {
        let report = serde_json::json!({
            "parts":[{"key":"demo:PART","pr":17,"merge_sha":"part-merge"}],
            "merged_not_done":1,
            "elapsed_seconds": 1.25,
            "budget_seconds": 180,
        });
        assert_eq!(
            super::render(&report, true),
            "refresh_ready\tstep=close\telapsed_seconds=1.250\tbudget_seconds=180\n\
             merged-part\tdemo:PART\t17\tpart-merge\nmerged-not-done\t1\n"
        );
    }
}
