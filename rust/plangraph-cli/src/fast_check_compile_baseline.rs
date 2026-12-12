//! Attribute preparation-only compiler errors by replaying the selected build on the bound base.

use super::{owned, readiness, target::Held, Result};
use pg_worker_core::{git::git, worktree};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    process::Command,
    time::Instant,
};

#[derive(Debug, Serialize, PartialEq, Eq, PartialOrd, Ord)]
struct Diagnostic {
    package: String,
    code: Option<String>,
    file: Option<String>,
    message: String,
}

/// Collect comparable errors without compiler locations, line numbers or checkout prefixes.
fn diagnostics(output: &[u8], root: &Path) -> BTreeSet<Diagnostic> {
    let prefix = format!("{}/", root.display());
    let relative = |text: &str| text.replace(&prefix, "");
    output
        .split(|byte| *byte == b'\n')
        .filter_map(|line| {
            let event: Value = serde_json::from_slice(line).ok()?;
            let message = &event["message"];
            if event["reason"] != "compiler-message" || message["level"] != "error" {
                return None;
            }
            let package = event["package_id"].as_str()?;
            let package = if package.starts_with("path+") {
                let (location, token) = package.rsplit_once('#')?;
                if token.contains('@') {
                    token.to_owned()
                } else {
                    format!("{}@{token}", location.rsplit('/').next()?)
                }
            } else {
                package.to_owned()
            };
            let file = message["spans"].as_array()?.iter().find_map(|span| {
                span["is_primary"].as_bool().filter(|primary| *primary)?;
                span["file_name"].as_str().map(relative)
            });
            Some(Diagnostic {
                package,
                code: message["code"]["code"].as_str().map(str::to_owned),
                file,
                message: relative(message["message"].as_str()?),
            })
        })
        .collect()
}

/// Remap only absolute repository paths, preserving package, target and feature flags.
fn remap(argument: &std::ffi::OsStr, from: &Path, to: &Path) -> std::ffi::OsString {
    let path = Path::new(argument);
    if let Ok(relative) = path.strip_prefix(from) {
        return to.join(relative).into_os_string();
    }
    if let Some((flag @ ("--manifest-path" | "--config"), value)) =
        argument.to_str().and_then(|arg| arg.split_once('='))
    {
        if let Ok(relative) = Path::new(value).strip_prefix(from) {
            return format!("{flag}={}", to.join(relative).display()).into();
        }
    }
    argument.to_owned()
}

/// Reuse the exact selector and compiler settings from the candidate in a reserved base checkout.
fn replay(
    root: &Path,
    base: &str,
    command: &Command,
    target: &Held,
    deadline: Instant,
) -> Result<(bool, BTreeSet<Diagnostic>)> {
    let checkout =
        worktree::Detached::add(root, base, "compile-base").map_err(|e| e.to_string())?;
    let path = checkout.path();
    let result = (|| {
        let identity = worktree::detached::git_dir(path).map_err(|e| e.to_string())?;
        let tree =
            git(root, &["rev-parse", &format!("{base}^{{tree}}")]).map_err(|e| e.to_string())?;
        owned::verify_checkout(path, &identity, base, &tree)?;
        let cache = tempfile::Builder::new()
            .prefix("compile-base-")
            .tempdir_in(&target.path)
            .map_err(|e| e.to_string())?;
        let mut baseline = Command::new(command.get_program());
        baseline
            .current_dir(path)
            .args(command.get_args().map(|arg| remap(arg, root, path)));
        for (key, value) in command.get_envs() {
            match value {
                Some(value) => baseline.env(key, remap(value, root, path)),
                None => baseline.env_remove(key),
            };
        }
        baseline
            .env("CARGO_TARGET_DIR", cache.path())
            .env("CARGO_BUILD_BUILD_DIR", cache.path());
        let output = readiness::compile(&baseline, deadline, target);
        owned::verify_checkout(path, &identity, base, &tree)?;
        let output = output.map_err(|e| e.to_string())?;
        Ok((output.status.success(), diagnostics(&output.stdout, path)))
    })();
    checkout.remove().map_err(|e| e.to_string())?;
    result
}

/// Record one zero-test attribution and keep the candidate red for every baseline outcome.
pub(super) fn record(
    root: &Path,
    base: &str,
    command: &Command,
    output: &[u8],
    target: &Held,
    deadline: Instant,
    results: Option<&Path>,
) -> Result<()> {
    let head = git(root, &["rev-parse", "HEAD"]).map_err(|e| e.to_string())?;
    let bound = git(
        root,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{base}^{{commit}}"),
        ],
    );
    let candidate = diagnostics(output, root);
    let (outcome, reason) = match &bound {
        _ if candidate.is_empty() => (
            "inconclusive",
            Some("no structured compiler diagnostics".to_owned()),
        ),
        Ok(base) => match replay(root, base, command, target, deadline) {
            Ok((true, _)) => ("candidate_failure", None),
            Ok((false, errors)) if errors == candidate => ("shared_baseline_failure", None),
            Ok((false, errors)) if !errors.is_empty() => ("candidate_failure", None),
            Ok((false, _)) => (
                "inconclusive",
                Some("base emitted no structured compiler diagnostics".into()),
            ),
            Err(error) => ("inconclusive", Some(error)),
        },
        Err(error) => ("inconclusive", Some(error.to_string())),
    };
    let packages: BTreeSet<_> = candidate.iter().map(|error| &error.package).collect();
    let row = json!({
        "head": head,
        "base": bound.ok(),
        "selector": command.get_args().map(|arg| arg.to_string_lossy()).collect::<Vec<_>>(),
        "tests_started": 0,
        "diagnostics": candidate,
        "outcome": outcome,
        "owner": if outcome == "shared_baseline_failure" { json!(packages) } else { json!("candidate") },
        "reason": reason,
    });
    println!("FAST-CHECK-COMPILE {row}");
    if let Some(results) = results {
        let path: PathBuf = results.with_extension("compile.json");
        crate::atomic::write(&path, format!("{row}\n").as_bytes()).map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The same primary Rust error is comparable across checkouts and shifted lines.
    #[test]
    fn compiler_diagnostic_identity_uses_repository_paths() {
        let row = |root: &str, line: u32| {
            json!({
            "reason": "compiler-message", "package_id": format!("path+file://{root}/demo#demo@1.0.0"),
            "message": {
                "level": "error", "code": {"code": "E0061"}, "message": "example diagnostic",
                "spans": [{"is_primary": true, "file_name": format!("{root}/src/lib.rs"), "line_start": line}],
            },
        }).to_string()
        };
        let head = diagnostics(row("/candidate", 5).as_bytes(), Path::new("/candidate"));
        let base = diagnostics(row("/baseline", 12).as_bytes(), Path::new("/baseline"));
        assert_eq!(head, base);
        let error = head.first().unwrap();
        assert_eq!(error.package, "demo@1.0.0");
        assert_eq!(error.file.as_deref(), Some("src/lib.rs"));
    }
}
