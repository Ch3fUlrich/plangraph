//! Identify the tool checkout and compare it with a freshly fetched origin/main.

use pg_worker_core::host_command;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

const FETCH_BUDGET: Duration = Duration::from_secs(20);
const QUERY_BUDGET: Duration = Duration::from_secs(10);

/// Print the checkout's own commit and the count of missing main commits, if known.
pub(super) fn report(
    checkout: &Path,
    allow_stale: bool,
    lines: &mut Vec<String>,
) -> Result<bool, String> {
    let head = git(checkout, &["rev-parse", "HEAD"], QUERY_BUDGET)
        .ok_or("cannot resolve the batch tool checkout HEAD")?;
    let behind = git(
        checkout,
        &[
            "fetch",
            "--quiet",
            "--no-tags",
            "origin",
            "+refs/heads/main:refs/remotes/origin/main",
        ],
        FETCH_BUDGET,
    )
    .and_then(|_| {
        git(
            checkout,
            &["rev-list", "--count", "HEAD..refs/remotes/origin/main"],
            QUERY_BUDGET,
        )
    })
    .and_then(|value| value.parse::<u64>().ok());
    let distance = behind.map_or_else(|| "unknown, no fetch".to_owned(), |count| count.to_string());
    lines.push(format!("checkout {head}; behind origin/main: {distance}"));
    if behind.is_some_and(|count| count > 0) {
        lines.push("warning: batch tool checkout is behind origin/main; update the checkout or pass --allow-stale".into());
        return Ok(allow_stale);
    }
    Ok(true)
}

/// Run a bounded Git command without inheriting caller Git repository configuration.
fn git(checkout: &Path, args: &[&str], budget: Duration) -> Option<String> {
    let mut command = Command::new("git");
    command.current_dir(checkout).args(args);
    host_command::output(&mut command, budget)
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .map(|text| text.trim().to_owned())
}
