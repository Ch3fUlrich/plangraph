//! Cut a plain branch in a private clone and publish it only after the pinned gate accepts it.
use super::{cut_gate, cut_ref, git};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// Resolve and preflight a plain cut before replaying or publishing any of its commits.
fn cut(
    repo: &Path,
    base: &str,
    branch: &str,
    sources: &str,
    python: &dyn Fn() -> Command,
) -> Result<Vec<String>, String> {
    let reference = format!("refs/heads/{branch}");
    git::require_absent_ref(repo, &reference)?;
    let base = cut_gate::resolve("cut", repo, base)?;
    let mut seen = BTreeSet::new();
    let sources = sources
        .split(',')
        .map(|source| {
            let id = cut_gate::resolve("cut", repo, source)?;
            if !seen.insert(id.clone()) {
                return Err(format!("cut: {id} is named twice"));
            }
            Ok(id)
        })
        .collect::<Result<Vec<_>, _>>()?;

    let checkout = git::Checkout::new(repo, &base)?;
    let path = checkout.path().to_owned();
    let outcome = cut_gate::with_gate(&path, &base, python, |pinned| {
        for id in &sources {
            let parents = git::out(&path, &["rev-list", "--parents", "-n", "1", id])?;
            if parents.split_whitespace().count() != 2 {
                return Err(format!("cut: {id} is not a single-parent commit"));
            }
            cut_gate::scan_commit(pinned, id, true).map_err(|err| format!("cut: {err}"))?;
        }
        for id in &sources {
            pick(&path, id)?;
        }
        let head = git::out(&path, &["rev-parse", "HEAD"])?;
        cut_gate::check_pinned(pinned, &base, &head)?;
        checkout.adopt_objects(&head)?;
        cut_ref::create(repo, &reference, &head)?;
        Ok(head)
    });
    let cleanup = checkout
        .dir
        .close()
        .err()
        .map(|err| format!("could not remove scratch clone {}: {err}", path.display()));
    finish(outcome, cleanup, branch, sources.len())
}

/// Keep success distinct from a cleanup error after the branch becomes visible.
pub(super) fn finish(
    outcome: Result<String, String>,
    cleanup: Option<String>,
    branch: &str,
    count: usize,
) -> Result<Vec<String>, String> {
    match outcome {
        Ok(head) => {
            let mut lines = vec![format!("cut {branch} {count} commits, head {head}")];
            lines.extend(cleanup.map(|err| format!("warning: {err}")));
            Ok(lines)
        }
        Err(error) => match cleanup {
            Some(err) => Err(format!("{error}\n{err}")),
            None => Err(error),
        },
    }
}

/// Replay one preflighted source and write its full ID using Git's trailer rules.
fn pick(checkout: &Path, source: &str) -> Result<(), String> {
    pick_at(checkout, source, None)
}

/// Pick with a fixed committer date when the train verifier must reconstruct the same commit.
pub(super) fn pick_at(checkout: &Path, source: &str, date: Option<&str>) -> Result<(), String> {
    let mut pick = git::command(checkout, None);
    pick.env("GIT_ATTR_NOSYSTEM", "1");
    if let Some(date) = date {
        pick.env("GIT_COMMITTER_DATE", date);
    }
    let output = pick
        .args(["cherry-pick", "--allow-empty", source])
        .output()
        .map_err(|err| format!("cut: cherry-pick {source}: {err}"))?;
    if !output.status.success() {
        return Err(format!(
            "cut: {source} does not apply: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let message = git::bytes(checkout, &["show", "-s", "--format=%B", "HEAD"])?;
    let message = String::from_utf8(message).map_err(|err| format!("cut: {source}: {err}"))?;
    let message = if cut_gate::py_lines(&message)
        .into_iter()
        .any(cut_gate::is_picked_line)
    {
        cut_gate::py_lines(&message)
            .into_iter()
            .filter(|line| !cut_gate::is_picked_line(line))
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        message
    };
    let mut trailers = git::command(checkout, None);
    trailers.args(["interpret-trailers", "--if-exists", "replace", "--trailer"]);
    trailers.arg(format!("Picked-From: {source}"));
    let message = message.trim_end_matches('\n');
    let rewritten = with_input(trailers, message.as_bytes(), "interpret trailers")?;
    let mut amend = git::command(checkout, None);
    if let Some(date) = date {
        amend.env("GIT_COMMITTER_DATE", date);
    }
    amend.args([
        "commit",
        "--amend",
        "--allow-empty",
        "--cleanup=verbatim",
        "-q",
        "-F",
        "-",
    ]);
    with_input(amend, &rewritten, "amend picked commit").map(|_| ())
}

/// Run a Git command that reads the message on standard input.
fn with_input(mut command: Command, input: &[u8], step: &str) -> Result<Vec<u8>, String> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("cut: {step}: {err}"))?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| format!("cut: {step}: missing child input pipe"))?;
    collect_with_writer(child, move || stdin.write_all(input), step)
}

/// Drain the child concurrently with the input writer and collect both results.
fn collect_with_writer(
    child: std::process::Child,
    write_input: impl FnOnce() -> std::io::Result<()> + Send,
    step: &str,
) -> Result<Vec<u8>, String> {
    let (write, output) = std::thread::scope(|scope| {
        let writer = scope.spawn(write_input);
        let output = child.wait_with_output();
        (writer.join(), output)
    });
    let output = output.map_err(|err| format!("cut: {step}: {err}"))?;
    if !output.status.success() {
        return Err(format!(
            "cut: {step}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    write
        .map_err(|_| format!("cut: {step}: input writer panicked"))?
        .map_err(|err| format!("cut: {step}: {err}"))?;
    Ok(output.stdout)
}

#[cfg(test)]
mod input_tests {
    use super::*;

    #[test]
    fn cut_reports_a_broken_pipe_and_a_panicked_input_writer() {
        let child = || {
            Command::new("git")
                .arg("--version")
                .stdout(Stdio::piped())
                .spawn()
                .unwrap()
        };
        let broken = collect_with_writer(
            child(),
            || Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe)),
            "fixture input",
        )
        .unwrap_err();
        assert!(broken.starts_with("cut: fixture input:"), "{broken}");
        let panic = collect_with_writer(child(), || panic!("fixture failure"), "fixture input")
            .unwrap_err();
        assert_eq!(panic, "cut: fixture input: input writer panicked");
    }
}

/// Dispatch the plain cut command from land-train.
pub(super) fn run_cli(
    flags: &BTreeMap<String, String>,
    python: &dyn Fn() -> Command,
) -> Result<Vec<String>, String> {
    cut_gate::reject_overrides("cut", flags)?;
    if let Some(flag) = flags
        .keys()
        .find(|flag| !matches!(flag.as_str(), "repo" | "base" | "branch" | "commits"))
    {
        return Err(format!("cut: unknown --{flag}"));
    }
    let need = |key| {
        flags
            .get(key)
            .map(String::as_str)
            .ok_or_else(|| format!("cut: missing --{key}"))
    };
    cut(
        Path::new(need("repo")?),
        need("base")?,
        need("branch")?,
        need("commits")?,
        python,
    )
}
