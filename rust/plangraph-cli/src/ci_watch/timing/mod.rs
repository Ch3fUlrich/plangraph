//! Publish nextest timing advisories and ingest the same-attempt artifact in CI Watch.
mod junit;
#[cfg(test)]
mod tests;

use super::{flake_artifact, github::Github, logs, Result};
use junit::{inspect, nextest_limit, Timing, THRESHOLD};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    fmt::Write,
    fs,
    io::{Cursor, Read},
    path::Path,
};

const TO_WORKFLOW: &str = "test-timing";
const REPORT: &str = "timing.json";
const MAX_REPORT: u64 = 1024 * 1024;

#[derive(Deserialize, Serialize)]
struct Report {
    run: u64,
    attempt: u64,
    head: String,
    timing: Timing,
}

/// Render escaped JUnit test IDs so names cannot insert GitHub workflow commands or HTML.
fn summary(timing: &Timing) -> String {
    let mut markdown = String::from("### Rust test timeout advisories\n\n");
    match timing {
        Timing::Missing => markdown.push_str("The nextest JUnit file is missing.\n"),
        Timing::Unavailable { reason } => {
            let _ = writeln!(markdown, "Timing unavailable ({reason}).");
        }
        Timing::Measured { test_count, slow } => {
            let _ = writeln!(
                markdown,
                "{} of {test_count} passing timing rows exceeded 60% of the test limit.\n",
                slow.len()
            );
            for entry in slow {
                let name = entry
                    .name
                    .replace(['\r', '\n'], " ")
                    .replace('&', "&amp;")
                    .replace('<', "&lt;")
                    .replace('>', "&gt;");
                let _ = writeln!(
                    markdown,
                    "- <code>{name}</code> used {:.3} s of {:.3} s",
                    entry.elapsed_secs, entry.limit_secs
                );
            }
        }
    }
    markdown
}

/// Generate a GitHub job summary and the data consumed by the watcher.
pub(super) fn publish(args: &[String]) -> Result<()> {
    let [config, junit, output, run, attempt, head] = args else {
        return Err(
            "usage: plangraph ci-watch --junit-summary NEXTEST_TOML JUNIT OUTPUT RUN ATTEMPT HEAD"
                .into(),
        );
    };
    let run = run.parse().map_err(|_| "invalid run ID")?;
    let attempt = attempt.parse().map_err(|_| "invalid attempt")?;
    let timing = if !Path::new(junit)
        .try_exists()
        .map_err(|_| "cannot locate JUnit")?
    {
        Timing::Missing
    } else {
        match fs::read_to_string(config)
            .map_err(|_| "cannot read nextest config".to_string())
            .and_then(|cfg| nextest_limit(&cfg))
        {
            Ok(limit) => inspect(Path::new(junit), limit),
            Err(reason) => Timing::Unavailable { reason },
        }
    };
    print!("{}", summary(&timing));
    let report = Report {
        run,
        attempt,
        head: head.clone(),
        timing,
    };
    let data = serde_json::to_vec(&report).map_err(|_| "cannot encode timing report")?;
    super::atomic::write(Path::new(output), &data).map_err(|_| "cannot write timing report".into())
}

/// Decode the named root file only, with a hard limit on expanded data.
fn archive(bytes: Vec<u8>) -> Result<Report> {
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|_| "invalid timing archive")?;
    if zip.len() != 1 {
        return Err("timing archive must contain one report".into());
    }
    let file = zip
        .by_index(0)
        .map_err(|_| "cannot read timing archive entry")?;
    if file.name() != REPORT || !file.is_file() || file.size() > MAX_REPORT {
        return Err("unexpected timing archive entry".into());
    }
    let mut data = Vec::new();
    file.take(MAX_REPORT + 1)
        .read_to_end(&mut data)
        .map_err(|_| "cannot read timing report")?;
    if data.len() as u64 > MAX_REPORT {
        return Err("timing report exceeds size limit".into());
    }
    serde_json::from_slice(&data).map_err(|_| "invalid timing report".into())
}

/// Read trusted green-run timing artifacts once and publish their findings locally.
pub(super) fn observe(gh: &mut impl Github, repo: &str, dir: &Path, run: &Value) -> Result<()> {
    if run["conclusion"] != "success" || flake_artifact::repository_id(run, repo).is_none() {
        return Ok(());
    }
    let (Some(id), Some(attempt), Some(head)) = (
        run["id"].as_u64(),
        run["run_attempt"].as_u64(),
        run["head_sha"].as_str(),
    ) else {
        return Ok(());
    };
    let ledger = dir.join(format!("{TO_WORKFLOW}-{id}-{attempt}.json"));
    if ledger.is_file() {
        return Ok(());
    }
    let prefix = format!("{TO_WORKFLOW}-{attempt}-");
    let mut slow = Vec::new();
    let mut artifacts = 0;
    for artifact in gh.flake_artifacts(id)? {
        let Some(name) = artifact["name"].as_str() else {
            continue;
        };
        if !name
            .strip_prefix(&prefix)
            .is_some_and(|part| matches!(part, "1" | "2" | "3"))
            || artifact["expired"] == true
        {
            continue;
        }
        let artifact_id = artifact["id"].as_u64().ok_or("timing artifact ID absent")?;
        let report = archive(gh.flake_archive(artifact_id)?)?;
        if (report.run, report.attempt, report.head.as_str()) != (id, attempt, head) {
            return Err("timing report does not match the run, attempt and head".into());
        }
        artifacts += 1;
        if let Timing::Measured { slow: rows, .. } = report.timing {
            slow.extend(
                rows.into_iter()
                    .filter(|row| {
                        row.limit_secs > 0.0 && row.elapsed_secs > row.limit_secs * THRESHOLD
                    })
                    .map(|mut row| {
                        row.name = logs::scrub(&row.name);
                        row
                    }),
            );
        }
    }
    if artifacts == 0 {
        return Ok(());
    }
    if !slow.is_empty() {
        let root = dir
            .parent()
            .ok_or("no state directory for the findings inbox")?;
        let message = format!(
            "{} Rust timing advisories in CI run {id}, attempt {attempt}",
            slow.len()
        );
        crate::oversight::record_ci_timing(
            root,
            id,
            attempt,
            &message,
            json!({
                "repository": repo, "run": id, "attempt": attempt, "sha": head, "tests": slow
            }),
        )?;
    }
    super::save(&ledger, &artifacts)
}
