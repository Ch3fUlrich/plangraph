//! Attribute named failures from one exact Tests attempt using part CI and frozen own-file diffs.
use super::train::{Manifest, PartIn};
use super::{build, cli, git, split};
use crate::ci_watch::{
    github::{Gh, Github},
    logs, open_heads,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Omit a part and its stack when the available evidence identifies one owner for every failure.
pub(super) fn attribute(
    repo: &Path,
    manifest: &Manifest,
    tests: &BTreeSet<String>,
    part_failures: &BTreeMap<String, BTreeSet<u64>>,
) -> Result<Option<(u64, Vec<PartIn>)>, String> {
    let owners = build::part_path_owners(repo, manifest)?;
    let mut matched = None;
    for test in tests {
        let file_owner = test
            .split("::")
            .next()
            .filter(|path| path.ends_with(".py"))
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
        if matched.replace(pr).is_some_and(|previous| previous != pr) {
            return Ok(None);
        }
    }
    let Some(pr) = matched else {
        return Ok(None);
    };
    let parts = selection(manifest);
    let dropped: BTreeSet<_> = split::with_descendants(&parts, pr)
        .into_iter()
        .map(|part| part.pr)
        .collect();
    Ok(Some((
        pr,
        parts
            .into_iter()
            .filter(|part| !dropped.contains(&part.pr))
            .collect(),
    )))
}

/// Project the frozen READY bindings of the included parts.
fn selection(manifest: &Manifest) -> Vec<PartIn> {
    manifest.parts.iter().map(PartIn::from).collect()
}

/// Read the exact attempt's failed jobs with the same test parser as CI Watch.
fn attempt_tests(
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
        tests.extend(logs::failures(&log).into_keys());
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
    let Some((pr, remaining)) = attribute(repo, &manifest, &tests, &part_failures)? else {
        return Ok(vec![format!(
            "{candidate}: missing unique test ownership in part CI evidence or frozen test-file diffs"
        )]);
    };
    if remaining.is_empty() {
        return Ok(vec![format!(
            "{candidate}: part #{pr}; no independent parts remain to rebuild"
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
        format!("{candidate}: failing test attributed to part #{pr}"),
        command.join(" "),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::land::build_tests::{part, Fx};
    use serde_json::{json, Value};

    struct Forge {
        row: Value,
        jobs_read: bool,
    }

    impl Github for Forge {
        fn value(&mut self, endpoint: &str) -> Result<Value, String> {
            assert_eq!(endpoint, "actions/runs/7/attempts/2");
            Ok(self.row.clone())
        }

        fn pages(&mut self, endpoint: &str, field: Option<&str>) -> Result<Vec<Value>, String> {
            assert_eq!(endpoint, "actions/runs/7/attempts/2/jobs?per_page=100");
            assert_eq!(field, Some("jobs"));
            self.jobs_read = true;
            Ok(vec![
                json!({"id": 40, "name": "pytest", "conclusion": "failure"}),
                json!({"id": 41, "name": "ci-gate", "conclusion": "failure"}),
            ])
        }

        fn page(&mut self, _: &str, _: Option<&str>) -> Result<Vec<Value>, String> {
            unreachable!("only an exact attempt is queried")
        }

        fn log(&mut self, job: u64) -> Result<String, String> {
            assert_eq!(job, 40);
            Ok("FAILED test_case.py::test_first - AssertionError".into())
        }

        fn rerun(&mut self, _: u64) -> Result<(), String> {
            unreachable!("attribution is read-only")
        }
    }

    #[test]
    fn reads_failed_jobs_only_for_the_red_attempt_on_the_frozen_head() {
        let repo = Fx::new();
        let head = repo.commit(&repo.base(), "test_case.py", "pass\n");
        let manifest = build::build(&repo.input(vec![part(1, &head, None)], "", None))
            .unwrap()
            .manifest
            .unwrap();
        let row = json!({
            "id": 7, "run_attempt": 2, "head_sha": manifest.train_sha,
            "path": super::super::go_verify::WORKFLOW_PATH, "status": "completed", "conclusion": "failure"
        });
        for (field, value) in [
            ("run_attempt", json!(1)),
            ("head_sha", json!(head)),
            ("conclusion", json!("success")),
            ("path", json!(".github/workflows/unrelated.yml")),
        ] {
            let mut forge = Forge {
                row: row.clone(),
                jobs_read: false,
            };
            forge.row[field] = value;
            assert!(attempt_tests(&mut forge, &manifest, 7, 2).is_err());
            assert!(!forge.jobs_read);
        }
        let mut forge = Forge {
            row,
            jobs_read: false,
        };
        let tests = attempt_tests(&mut forge, &manifest, 7, 2).unwrap();
        assert_eq!(tests, BTreeSet::from(["test_case.py::test_first".into()]));
    }

    #[test]
    fn red_train_attributes_only_an_exclusive_test_and_omits_its_stack() {
        let fx = Fx::new();
        let base = fx.base();
        let root = fx.commit(&base, "test_root.py", "root\n");
        let root = fx.commit(&root, "test_shared.py", "root\n");
        let child = fx.commit(&root, "test_child.py", "child\n");
        let child = fx.commit(&child, "test_shared.py", "child\n");
        let independent = fx.commit(&base, "test_other.py", "other\n");
        let parts = vec![
            part(1, &root, None),
            part(2, &child, Some((1, &root))),
            part(3, &independent, None),
        ];
        let mut manifest = build::build(&fx.input(parts, "", None))
            .unwrap()
            .manifest
            .unwrap();
        let retained = manifest.parts.iter_mut().find(|part| part.pr == 3).unwrap();
        retained.own_base = Some(base.clone());
        let attribute = |ids: &[&str]| {
            let tests = ids.iter().map(|id| id.to_string()).collect::<BTreeSet<_>>();
            attribute(fx.path(), &manifest, &tests, &BTreeMap::new()).unwrap()
        };
        let (pr, rest) = attribute(&["test_root.py::test_a"]).unwrap();
        assert_eq!(pr, 1);
        assert_eq!(rest.iter().map(|part| part.pr).collect::<Vec<_>>(), [3]);
        assert_eq!(rest[0].own_base.as_deref(), Some(base.as_str()));
        assert!(attribute(&["test_unknown.py::test_a"]).is_none());
        assert!(attribute(&["test_shared.py::test_a"]).is_none());
        assert!(attribute(&["test_root.py::test_a", "test_other.py::test_b"]).is_none());
    }

    #[test]
    fn exact_part_ci_can_attribute_an_unchanged_test_but_conflicts_are_ambiguous() {
        let fx = Fx::new();
        let base = fx.base();
        let left = fx.commit(&base, "left.txt", "left\n");
        let right = fx.commit(&base, "test_right.py", "right\n");
        let parts = vec![part(1, &left, None), part(2, &right, None)];
        let manifest = build::build(&fx.input(parts, "", None))
            .unwrap()
            .manifest
            .unwrap();
        let unchanged = "test_existing.py::test_regression".to_owned();
        let right_test = "test_right.py::test_regression".to_owned();
        let evidence = BTreeMap::from([
            (unchanged.clone(), BTreeSet::from([1])),
            (right_test.clone(), BTreeSet::from([1])),
        ]);
        let attribute_one =
            |test| attribute(fx.path(), &manifest, &BTreeSet::from([test]), &evidence).unwrap();
        let (owner, remaining) = attribute_one(unchanged).unwrap();
        assert_eq!(owner, 1);
        assert_eq!(
            remaining.iter().map(|part| part.pr).collect::<Vec<_>>(),
            [2]
        );
        assert!(attribute_one(right_test).is_none());
    }
}
