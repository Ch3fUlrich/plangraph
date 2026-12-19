//! Exact destination lookup for the native head gate.
use super::git;
use std::{path::Path, process::Command};

/// Read the advertised push tip and fetch its object from that same endpoint when needed.
pub(super) fn remote_head(
    cwd: &Path,
    target: &str,
    command: &impl Fn(&str) -> Command,
) -> Result<Option<String>, String> {
    git(cwd, &["check-ref-format", target])?;
    let output = |args: &[&str]| {
        pg_worker_core::host_command::output(
            command("git")
                .current_dir(cwd)
                .env("GIT_TERMINAL_PROMPT", "0")
                .args(args),
            std::time::Duration::from_secs(30),
        )
        .map_err(|_| format!("could not inspect origin's destination for {target}"))
        .and_then(|bytes| String::from_utf8(bytes).map_err(|error| error.to_string()))
    };
    let endpoint = output(&["remote", "get-url", "--push", "--all", "origin"])?;
    let urls: Vec<_> = endpoint.lines().collect();
    let [url] = urls.as_slice() else {
        return Err("head gate requires one origin push destination".into());
    };
    let response = output(&["ls-remote", "--refs", "--", url, target])?;
    // Git also advertises names with the supplied pattern as a slash-delimited suffix.
    let rows: Vec<_> = response
        .lines()
        .filter(|line| line.split_once('\t').is_none_or(|(_, name)| name == target))
        .collect();
    let head = match rows.as_slice() {
        [] => return Ok(None),
        [line] => line
            .strip_suffix(&format!("\t{target}"))
            .filter(|head| {
                matches!(head.len(), 40 | 64) && head.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
            .ok_or("head gate received an invalid origin tip")?,
        _ => return Err("head gate received multiple origin tips".into()),
    };
    let exists = || git(cwd, &["cat-file", "-e", &format!("{head}^{{commit}}")]);
    if exists().is_err() {
        output(&[
            "fetch",
            "--no-tags",
            "--no-write-fetch-head",
            "--",
            url,
            target,
        ])?;
        exists()?;
    }
    Ok(Some(head.into()))
}
