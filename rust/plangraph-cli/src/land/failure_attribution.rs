//! Attribute named failures from one exact Tests attempt using part CI and frozen own-file diffs.
use super::train::{Manifest, PartIn};
use super::{build, cli, git, split};
use crate::ci_watch::{
    github::{Gh, Github},
    logs, open_heads,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

type AttributedSelection = (BTreeSet<u64>, Vec<PartIn>);

/// Omit each implicated stack when the available evidence identifies one owner per failure.
pub(super) fn attribute(
    repo: &Path,
    manifest: &Manifest,
    tests: &BTreeSet<String>,
    part_failures: &BTreeMap<String, BTreeSet<u64>>,
) -> Result<Option<AttributedSelection>, String> {
    let owners = build::part_path_owners(repo, manifest)?;
    let mut matched = BTreeSet::new();
    let packages = std::cell::OnceCell::new();
    for test in tests {
        let pytest_path = test.split("::").next().filter(|path| path.ends_with(".py"));
        let rust_path = crate::ci_watch::train_reds::rust_case(test).and_then(|case| {
            let ("--test", target) = case.target? else {
                return None;
            };
            let packages = packages.get_or_init(|| train_packages(repo, &manifest.train_sha));
            let packages = packages.as_ref().ok()?;
            let mut matching = packages
                .iter()
                .filter(|package| package.name == case.package);
            let owner = matching.next()?;
            if matching.next().is_some() {
                return None;
            }
            let directory = owner.manifest.strip_suffix("/Cargo.toml")?;
            Some(format!("{directory}/tests/{target}.rs"))
        });
        let file_owner = pytest_path
            .or(rust_path.as_deref())
            .and_then(|path| owners.get(path.as_bytes()))
            .and_then(|candidates| match candidates.as_slice() {
                [pr] => Some(*pr),
                _ => None,
            });
        let mut candidates = part_failures.get(test).cloned().unwrap_or_default();
        candidates.extend(file_owner);
        if candidates.len() != 1 {
            return Ok(None);
        }
        let pr = *candidates.first().expect("a unique candidate");
        if !manifest.parts.iter().any(|part| part.pr == pr) {
            return Ok(None);
        }
        matched.insert(pr);
    }
    if matched.is_empty() {
        return Ok(None);
    }
    let parts = selection(manifest);
    let dropped: BTreeSet<_> = matched
        .into_iter()
        .flat_map(|pr| split::with_descendants(&parts, pr))
        .map(|part| part.pr)
        .collect();
    let remaining = parts
        .into_iter()
        .filter(|part| !dropped.contains(&part.pr))
        .collect();
    Ok(Some((dropped, remaining)))
}

/// Use the same Cargo package inventory as fast checks, pinned to the failed train.
fn train_packages(
    repo: &Path,
    head: &str,
) -> Result<Vec<crate::fast_check_packages::Package>, String> {
    let paths = git::bytes(
        repo,
        &["ls-tree", "-rz", "--name-only", head, "--", "rust/"],
    )?;
    let paths = paths
        .split(|byte| *byte == 0)
        .filter(|path| {
            path.ends_with(b"/Cargo.toml")
                && !path
                    .split(|byte| *byte == b'/')
                    .any(|part| part == b"target")
        })
        .map(|path| String::from_utf8(path.to_vec()).map_err(|error| error.to_string()))
        .collect::<Result<Vec<_>, _>>()?;
    crate::fast_check_packages::packages_from(paths, &[], true, false, |path| {
        let blob = git::bytes(repo, &["show", &format!("{head}:{path}")])?;
        String::from_utf8(blob).map_err(|error| error.to_string())
    })
}

/// Project the frozen READY bindings of the included parts.
fn selection(manifest: &Manifest) -> Vec<PartIn> {
    manifest.parts.iter().map(PartIn::from).collect()
}

/// Read the exact attempt's failed jobs with the same test parser as CI Watch.
pub(super) fn attempt_tests(
    gh: &mut impl Github,
    manifest: &Manifest,
    run: u64,
    attempt: u64,
) -> Result<BTreeSet<String>, String> {
    let endpoint = format!("actions/runs/{run}/attempts/{attempt}");
    let row = gh.value(&endpoint)?;
    if row["id"] != run
        || row["run_attempt"] != attempt
        || row["head_sha"] != manifest.train_sha
        || row["path"] != super::go_verify::WORKFLOW_PATH
        || row["status"] != "completed"
        || row["conclusion"] != "failure"
    {
        return Err(format!(
            "run {run} attempt {attempt} is not a completed red Tests attempt on {}",
            manifest.train_sha
        ));
    }
    let mut tests = BTreeSet::new();
    for job in gh.pages(&format!("{endpoint}/jobs?per_page=100"), Some("jobs"))? {
        // The rollup repeats upstream failures and cannot supply its own test IDs.
        if !crate::ci_watch::failed(&job) || job["name"] == "ci-gate" {
            continue;
        }
        let job_id = job["id"].as_u64().ok_or("missing failed job ID")?;
        let log = gh.log(job_id)?;
        if log.contains("[log truncated") {
            return Ok(BTreeSet::new());
        }
        let named = logs::named_failures(&log);
        if named.is_empty() {
            return Ok(BTreeSet::new());
        }
        let has_rust_targets = named
            .iter()
            .any(|test| crate::ci_watch::train_reds::rust_case(test).is_some());
        tests.extend(named.into_iter().filter(|test| {
            !has_rust_targets
                || crate::ci_watch::train_reds::rust_case(test).is_some()
                || test
                    .split("::")
                    .next()
                    .is_some_and(|path| path.ends_with(".py"))
        }));
    }
    Ok(tests)
}

/// Read a frozen train and print a fresh build command after removing the implicated stack.
pub(super) fn run(home: &Path, flags: &BTreeMap<String, String>) -> Result<Vec<String>, String> {
    let need = |flag: &str| {
        flags
            .get(flag)
            .map(String::as_str)
            .ok_or_else(|| format!("attribute-failure requires --{flag}"))
    };
    let number = |flag: &str| {
        need(flag)?
            .parse::<u64>()
            .ok()
            .filter(|n| *n > 0)
            .ok_or_else(|| format!("attribute-failure requires a positive --{flag}"))
    };
    let repo = Path::new(need("repo")?);
    let manifest: Manifest = cli::read(need("manifest")?)?;
    let run = number("run")?;
    let attempt = number("attempt")?;
    let candidate = format!(
        "Tests run {run} attempt {attempt} head {}",
        manifest.train_sha
    );
    let resolutions = flags
        .get("resolution-log")
        .map(|path| cli::adopted_from_log(path, &manifest.build))
        .transpose()?
        .unwrap_or_default();
    let protected = flags
        .get("protected")
        .map(|paths| paths.split(',').map(str::to_owned).collect::<Vec<_>>())
        .unwrap_or_default();
    build::verify_manifest_with(
        repo,
        &manifest,
        &selection(&manifest),
        &resolutions,
        &protected,
    )?;
    let origin = git::out(repo, &["remote", "get-url", "origin"])?;
    let mut gh = Gh {
        repo: crate::ci_watch::github::repository(&origin)?,
    };
    let tests = attempt_tests(&mut gh, &manifest, run, attempt)?;
    let heads = manifest
        .parts
        .iter()
        .map(|part| (part.pr, part.head.as_str()))
        .collect();
    let part_failures = open_heads::part_failure_owners(home, &gh.repo, &heads)?;
    let Some((dropped, remaining)) = attribute(repo, &manifest, &tests, &part_failures)? else {
        return Ok(vec![format!(
            "{candidate}: missing unique test ownership in part CI evidence or frozen test-file diffs"
        )]);
    };
    let dropped = dropped
        .iter()
        .map(|pr| format!("#{pr}"))
        .collect::<Vec<_>>()
        .join(", ");
    if remaining.is_empty() {
        return Ok(vec![format!(
            "{candidate}: evicted {dropped}; no independent parts remain to rebuild"
        )]);
    }
    let parts_file = need("parts")?;
    let name = need("name")?;
    if name == manifest.build {
        return Err("attribute-failure requires a fresh build name".into());
    }
    let mut command = vec!["plangraph".to_owned(), "land-train".into(), "build".into()];
    for flag in [
        "repo",
        "base",
        "name",
        "parts",
        "accept-dir",
        "grant-digest",
        "snapshot-position",
    ] {
        command.push(format!("--{flag}"));
        command.push(crate::site::host_run::sh_quote(need(flag)?));
    }
    for flag in ["single-seat", "attributes", "protected", "out", "cap"] {
        if let Some(value) = flags.get(flag) {
            command.push(format!("--{flag}"));
            command.push(crate::site::host_run::sh_quote(value));
        }
    }
    let path = Path::new(parts_file);
    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(directory).map_err(|error| error.to_string())?;
    serde_json::to_writer_pretty(&mut file, &remaining).map_err(|error| error.to_string())?;
    file.persist_noclobber(path)
        .map_err(|error| format!("cannot publish rebuild parts file: {error}"))?;
    Ok(vec![
        format!("{candidate}: evicted {dropped} after failure attribution"),
        command.join(" "),
    ])
}

#[cfg(test)]
#[path = "failure_attribution_tests.rs"]
mod tests;
