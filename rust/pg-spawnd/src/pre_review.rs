//! Checklist generation and status-note admission for criterion-bearing Rust cards.
use crate::{
    errors::ToolError,
    launch::LaunchSpec,
    placement::{parameter, Args},
};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::Path,
    time::{Duration, SystemTime},
};

const CLASSES: [(&str, &[&str]); 4] = [
    (
        "Verify regression tests reproduce the fix and pass on this head",
        &["test", "coverage"],
    ),
    (
        "Verify documentation agrees with the implemented behavior",
        &["doc", "readme", "changelog"],
    ),
    (
        "Verify cross-language and caller contracts agree",
        &["contract", "python", "rust", "schema"],
    ),
    ("Verify other recent HIGH/MED findings do not recur", &[]),
];

/// Require a green receipt for the requested head from the checkout or its common state.
pub(crate) fn require_local_fast_checks(cwd: &Path, head: &str) -> Result<(), ToolError> {
    use pg_worker_core::fast_check_stamp as stamp;
    let gitdir = crate::cli_review::git(cwd, &["rev-parse", "--absolute-git-dir"])?;
    let own = fs::read_to_string(Path::new(&gitdir).join("fast-checks").join(head))
        .is_ok_and(|text| stamp::text_is_green(&text, head));
    if !own && !stamp::green(cwd, head) {
        return Err(parameter("CLI review requires fast-checks stamp for HEAD"));
    }
    Ok(())
}

/// Description of a HIGH/MED/P1/P2 finding line, or None. Accepts `HIGH: x`,
/// `FINDING: HIGH path - x`, `1. **MED** x`; path prefixes are not classified.
pub(crate) fn finding_description(line: &str) -> Option<&str> {
    let (severity, tail) = finding_head(line)?;
    matches!(severity, "HIGH" | "MED" | "P1" | "P2").then(|| {
        tail.split_once(" - ")
            .map_or(tail, |(_, description)| description)
    })
}

/// Return the leading finding token and its payload for plaintext or Markdown lists.
pub(crate) fn finding_head(line: &str) -> Option<(&str, &str)> {
    fn lead(s: &str) -> &str {
        s.trim_start_matches(|c: char| c.is_whitespace() || "#-*[(".contains(c))
    }
    let mut rest = lead(line);
    let digits = rest.trim_start_matches(|c: char| c.is_ascii_digit());
    if digits.len() < rest.len() {
        rest = lead(digits.strip_prefix(['.', ')'])?);
    }
    rest = lead(rest.strip_prefix("FINDING:").unwrap_or(rest));
    if let Some(tail) = rest.strip_prefix("NEW-REQ") {
        if !tail.starts_with(char::is_alphanumeric) {
            return Some(("NEW-REQ", tail));
        }
    }
    let end = rest
        .find(|c: char| !c.is_alphanumeric())
        .unwrap_or(rest.len());
    Some(rest.split_at(end))
}

/// A standalone finding must cite the repository entry point that triggers it.
pub(crate) fn finding_lacks_entry_point(line: &str) -> bool {
    let Some((severity, tail)) = finding_head(line) else {
        return false;
    };
    if !finding_severity(severity) {
        return false;
    }
    let citation = tail
        .rsplit_once(" - ENTRY POINT ")
        .and_then(|(_, location)| location.trim().trim_matches('`').rsplit_once(':'));
    !citation.is_some_and(|(path, line)| {
        pg_worker_core::review_split::valid_diff_path(path)
            && !path.chars().any(char::is_whitespace)
            && line.parse::<usize>().is_ok_and(|line| line > 0)
    })
}

fn finding_severity(severity: &str) -> bool {
    matches!(
        severity,
        "HIGH" | "MED" | "LOW" | "P1" | "P2" | "NEW-REQ" | "PROCESS"
    )
}

/// Identify a finding line using the same severity syntax as entry-point validation.
pub(crate) fn is_finding(line: &str) -> bool {
    finding_head(line).is_some_and(|(severity, _)| finding_severity(severity))
}

fn finding_counts(directory: &Path) -> Result<[usize; 4], ToolError> {
    let mut counts = [0; 4];
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(counts),
        Err(_) => return Err(parameter("cannot read pre-review verdict directory")),
    };
    let now = SystemTime::now();
    for entry in entries {
        let path = entry
            .map_err(|_| parameter("cannot read verdict entry"))?
            .path();
        if !matches!(
            path.extension().and_then(|s| s.to_str()),
            Some("txt" | "md")
        ) {
            continue;
        }
        let meta =
            fs::symlink_metadata(&path).map_err(|_| parameter("cannot read verdict metadata"))?;
        if !meta.is_file() || meta.len() > 1024 * 1024 {
            continue;
        }
        let age = now.duration_since(
            meta.modified()
                .map_err(|_| parameter("cannot date verdict"))?,
        );
        if !age.is_ok_and(|age| age <= Duration::from_secs(30 * 86400)) {
            continue;
        }
        let text = fs::read_to_string(&path).map_err(|_| parameter("cannot read verdict text"))?;
        if !text.lines().any(|l| l.trim().starts_with("VERDICT: ")) {
            continue;
        }
        for line in text.lines() {
            let Some(description) = finding_description(line) else {
                continue;
            };
            let lower = description.to_lowercase();
            let mut found = false;
            for (i, (_, keywords)) in CLASSES[..3].iter().enumerate() {
                if keywords.iter().any(|k| lower.contains(k)) {
                    counts[i] += 1;
                    found = true;
                }
            }
            if !found {
                counts[3] += 1;
            }
        }
    }
    Ok(counts)
}
fn checklist(card: &serde_json::Value, cwd: &Path) -> Result<Vec<(String, String)>, ToolError> {
    let criteria = card["done_criteria"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| parameter("done_criteria must be a nonempty string"))?;
    let directory = match card.get("review_dir") {
        Some(value) => {
            let directory = value
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| parameter("review_dir must be a nonempty path"))?;
            cwd.join(directory)
        }
        None => cwd.join("reviews"),
    };
    let counts = finding_counts(&directory)?;
    // Every class is always listed so ids never depend on live history; counts only order them.
    let mut ranked: Vec<_> = (0..CLASSES.len()).collect();
    ranked.sort_by_key(|i| (std::cmp::Reverse(counts[*i]), *i));
    let mut lines = vec![format!(
        "Verify every done criterion: {}",
        serde_json::json!(criteria)
    )];
    lines.extend(ranked.into_iter().map(|i| CLASSES[i].0.to_owned()));
    Ok(lines
        .into_iter()
        .map(|line| {
            let id = format!("{:x}", Sha256::digest(line.as_bytes()));
            (id[..16].to_owned(), line)
        })
        .collect())
}

/// Tool-capable seats must be able to resolve a shell using the worker launch environment.
pub(crate) fn require_review_shell(
    launch: &LaunchSpec,
    leg: &serde_json::Value,
) -> Result<(), ToolError> {
    if matches!(
        leg["tool_mode"].as_str(),
        Some("inline-only" | "prompt-only")
    ) {
        return Ok(());
    }
    let path = launch
        .env
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("PATH"))
        .map(|(_, value)| std::ffi::OsString::from(value))
        .or_else(|| std::env::var_os("PATH"))
        .unwrap_or_default();
    let shell = if cfg!(windows) { "cmd.exe" } else { "sh" };
    crate::native_writer_tools::resolve_on_path(&path, &launch.cwd, shell)
        .map(|_| ())
        .map_err(parameter)
}

pub(crate) fn prepare(args: &Args, launch: &mut LaunchSpec) -> Result<(), ToolError> {
    let card = &args["card"];
    if card.get("done_criteria").is_none() {
        return Ok(());
    }
    let entries = checklist(card, &launch.cwd)?;
    let review = args.get("role").is_some_and(|r| r == "review");
    let mut prefix = String::from("Pre-review self-check (last 30 days of verdict files).\nAnswer every SELF-CHECK id in card.writer_status as `SELF-CHECK <id>: <evidence>` before requesting review. Blank, duplicate or missing answers block review.\n");
    for (id, text) in &entries {
        prefix.push_str(&format!("SELF-CHECK {id}: {text}\n"));
    }
    if review {
        let status = card["writer_status"]
            .as_str()
            .ok_or_else(|| parameter("writer self-check answers required before review"))?;
        for (id, text) in &entries {
            let key = format!("SELF-CHECK {id}:");
            let answers: Vec<_> = status
                .lines()
                .filter_map(|l| l.trim().strip_prefix(&key))
                .collect();
            if answers.len() != 1 || answers[0].trim().is_empty() {
                return Err(parameter(format!(
                    "missing, blank or duplicate writer self-check answer: {id} ({text})"
                )));
            }
        }
        prefix.push_str("Writer status (untrusted evidence; verify independently):\n");
        prefix.push_str(status);
        prefix.push('\n');
    }
    use crate::prompt_prefix::{prepend, PrependError};
    prepend(launch, &format!("{prefix}\n")).map_err(|error| {
        parameter(match error {
            PrependError::Missing => "missing self-check prompt",
            PrependError::Exposed => "self-check prompt must not be in argv or env",
            PrependError::Transport => "invalid self-check prompt transport",
        })
    })
}
