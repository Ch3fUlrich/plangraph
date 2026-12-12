//! Replay a named failure once when its source file is outside the checked diff.

use super::{red, target, Result, Step};
use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

/// Turn the previous attempt's named failures into exact test steps for this checkout.
pub(super) fn previous_steps(root: &Path) -> Result<Vec<(Option<String>, Step)>> {
    let Some(payload) = std::env::var_os("PG_FAST_CHECK_PREVIOUS_RED") else {
        return Ok(Vec::new());
    };
    let selectors: BTreeSet<String> = serde_json::from_str(&payload.to_string_lossy())
        .map_err(|error| format!("invalid previous fast-check failures: {error}"))?;
    let packages = if selectors
        .iter()
        .any(|row| previous_rust_case(row).is_some())
    {
        crate::fast_check_packages::packages(root, &[], true, false)?
    } else {
        Vec::new()
    };
    let mut steps = Vec::new();
    for selector in selectors {
        let step = if let Some(node) = selector.strip_prefix("pytest ") {
            if !super::replay::valid_node(node) {
                continue;
            }
            super::step(
                "affected-tests",
                &["python3", "-m", "pytest", "-q", "--", node],
            )
        } else if let Some(case) = previous_rust_case(&selector) {
            let Some(package) = packages.iter().find(|package| package.name == case.package) else {
                return Err(format!(
                    "previous fast check: missing package {}",
                    case.package
                ));
            };
            let mut args = [
                "cargo",
                "test",
                "--manifest-path",
                &package.manifest,
                "-p",
                case.package,
            ]
            .map(String::from)
            .to_vec();
            if let Some((kind, name)) = case.target {
                args.extend([kind.into(), name.into()]);
            } else {
                args.push("--lib".into());
            }
            args.extend(["--".into(), "--exact".into(), case.test.into()]);
            Step {
                label: format!("{}/previous/test", case.package),
                args: super::selector::test_command(&package.manifest, args),
            }
        } else {
            continue;
        };
        steps.push((Some(selector), step));
    }
    Ok(steps)
}

/// Decode the libtest report's package/target identity using the train replay name rules.
fn previous_rust_case(selector: &str) -> Option<crate::ci_watch::train_reds::RustCase<'_>> {
    let (binary, test) = selector.strip_prefix("rust ")?.split_once(' ')?;
    let (package, target) = binary.split_once('/')?;
    let target = match target {
        "lib" => None,
        _ => {
            let (kind, name) = target.split_once('/')?;
            let flag = match kind {
                "test" => "--test",
                "bin" => "--bin",
                _ => return None,
            };
            Some((flag, name))
        }
    };
    let spelling = match target {
        None => format!("{package} {test}"),
        Some(("--bin", name)) => format!("{package}::bin/{name} {test}"),
        Some((_, name)) => format!("{package}::{name} {test}"),
    };
    crate::ci_watch::train_reds::rust_case(&spelling)?;
    Some(crate::ci_watch::train_reds::RustCase {
        package,
        target,
        test,
    })
}

/// Whether an exit code is a test failure: pytest and the shell exit 1, `cargo test` exits 101.
pub(super) fn is_test_failure(step: &Step, code: Option<i32>) -> bool {
    code == Some(1) || (code == Some(101) && step.label.ends_with("/test"))
}

/// Locate a Rust definition in its package and refuse ambiguous source ownership.
fn unchanged_rust_test(root: &Path, paths: &[String], dir: &str, test: &str) -> bool {
    let Some(name) = test.rsplit("::").next() else {
        return false;
    };
    let output = Command::new("git")
        .current_dir(root)
        .args([
            "grep",
            "-l",
            "-z",
            "-F",
            "-e",
            &format!("fn {name}("),
            "--",
            dir,
        ])
        .output();
    let Ok(output) = output else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    let Ok(list) = String::from_utf8(output.stdout) else {
        return false;
    };
    let mut files = list.split_terminator('\0');
    files
        .next()
        .is_some_and(|file| !paths.iter().any(|path| path == file))
        && files.next().is_none()
}

/// Select the exact original target and case, preserving its Temporal wrapper if present.
fn rust_command(
    root: &Path,
    paths: &[String],
    step: &Step,
    binary: &str,
    test: &str,
) -> Option<Vec<String>> {
    let start = step
        .args
        .windows(2)
        .position(|words| words == ["cargo", "test"])?;
    let package_at = step.args.iter().skip(start).position(|arg| arg == "-p")? + start + 1;
    let package = step.args.get(package_at)?;
    let manifest = step.args.get(start + 3)?;
    let kind = binary
        .strip_prefix(&format!("{package}/"))
        .unwrap_or(binary);
    let mut args = step.args[..=package_at].to_vec();
    let directory = if manifest == "rust/Cargo.toml" {
        // Package names need not match their directories (for example pg-worker-core).
        crate::fast_check_packages::packages(root, paths, true, false)
            .ok()?
            .into_iter()
            .find(|candidate| candidate.name == *package)?
            .manifest
    } else {
        manifest.clone()
    };
    let directory = directory.strip_suffix("/Cargo.toml")?;
    let file = match kind {
        "lib" => {
            args.push("--lib".into());
            None
        }
        _ => {
            let (kind, name) = kind.split_once('/')?;
            let file = match kind {
                "test" => format!("{directory}/tests/{name}.rs"),
                "bin" => format!("{directory}/src/bin/{name}.rs"),
                _ => return None,
            };
            args.extend([format!("--{kind}"), name.to_owned()]);
            Some(file)
        }
    };
    if file.is_some_and(|file| paths.contains(&file))
        || !unchanged_rust_test(root, paths, directory, test)
    {
        return None;
    }
    args.extend(["--".into(), "--exact".into(), test.into()]);
    Some(args)
}

/// Use the original step's scrubbed environment and retry only a confirmed unchanged test.
pub(super) fn replay(
    root: &Path,
    paths: &[String],
    step: &Step,
    environment: &Command,
    failure: &str,
    lease: Option<&impl target::SlotRef>,
) -> bool {
    let (program, args) = if let Some(node) = failure.strip_prefix("pytest ") {
        let Some((file, _)) = node.split_once("::") else {
            return false;
        };
        let path = PathBuf::from(file);
        if paths.iter().any(|path| path == file)
            || !path
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
            || !root.join(path).is_file()
        {
            return false;
        }
        (
            "python3".into(),
            ["-m", "pytest", "-q", "--", node]
                .map(String::from)
                .to_vec(),
        )
    } else if let Some((binary, test)) = failure
        .strip_prefix("rust ")
        .and_then(|row| row.split_once(' '))
    {
        let Some(args) = rust_command(root, paths, step, binary, test) else {
            return false;
        };
        (args[0].clone(), args[1..].to_vec())
    } else {
        return false;
    };
    let mut command = Command::new(&program);
    command.current_dir(root).args(args);
    for (key, value) in environment.get_envs() {
        if let Some(value) = value {
            command.env(key, value);
        } else {
            command.env_remove(key);
        }
    }
    if program == "python3" {
        // The original selector runs the proposed sources with ambient Python paths scrubbed.
        command.env("PYTHONPATH", root.join("src"));
    }
    let mut red_tests = Vec::new();
    let result = if program == "python3" {
        red::pytest(&mut command, &mut red_tests)
    } else if let Some(lease) = lease {
        target::run_step(&mut command, &program, lease, &mut red_tests)
    } else {
        return false;
    };
    if result.is_ok_and(|status| status.success()) {
        println!("fast-checks flake: {failure}");
        return true;
    }
    false
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use pg_worker_core::executable_test_support::write_script;

    /// Cargo failure rows preserve the exact target and test, including for binaries.
    #[test]
    fn previous_rust_failure_selects_its_package_target_and_test() {
        for (row, target) in [
            ("rust example/lib tests::red", None),
            (
                "rust example/test/smoke tests::red",
                Some(("--test", "smoke")),
            ),
            ("rust example/bin/tool tests::red", Some(("--bin", "tool"))),
        ] {
            let case = previous_rust_case(row).unwrap();
            assert_eq!(case.package, "example");
            assert_eq!(case.target, target);
            assert_eq!(case.test, "tests::red");
        }
        assert!(previous_rust_case("rust example/test/--bad tests::red").is_none());
    }

    /// A Rust replay selects the original integration binary and exact named test.
    #[test]
    fn rust_replay_targets_one_unchanged_case() {
        use pg_worker_core::git::git;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let file = "rust/worker/tests/fixture.rs";
        std::fs::create_dir_all(root.join("rust/worker/tests")).unwrap();
        std::fs::write(root.join(file), "#[test]\nfn failed_test() {}\n").unwrap();
        git(root, &["init"]).unwrap();
        git(root, &["add", file]).unwrap();
        let step = super::super::step(
            "pg-worker/integration/test",
            &[
                "cargo",
                "test",
                "--manifest-path",
                "rust/worker/Cargo.toml",
                "-p",
                "pg-worker",
                "--no-fail-fast",
                "--test",
                "fixture",
                "--test",
                "other",
            ],
        );
        let replay = |paths: &[String]| {
            rust_command(root, paths, &step, "pg-worker/test/fixture", "failed_test")
        };
        assert_eq!(
            replay(&[]).unwrap(),
            [
                "cargo",
                "test",
                "--manifest-path",
                "rust/worker/Cargo.toml",
                "-p",
                "pg-worker",
                "--test",
                "fixture",
                "--",
                "--exact",
                "failed_test"
            ]
        );
        assert!(replay(&[file.into()]).is_none());
    }

    /// `cargo test` exits 101 on a test failure, and that exit is replayable for test steps only.
    #[test]
    fn cargo_test_exit_101_is_a_replayable_failure() {
        let tests = super::super::step("pg-worker/unit/test", &["cargo"]);
        let lint = super::super::step("pg-worker/unit/clippy", &["cargo"]);
        assert!(is_test_failure(&tests, Some(1)));
        assert!(is_test_failure(&tests, Some(101)));
        assert!(!is_test_failure(&lint, Some(101)));
        assert!(!is_test_failure(&tests, Some(2)));
        assert!(!is_test_failure(&tests, None));
    }

    /// Only the unchanged test may run, and the replay command receives exactly one node ID.
    #[test]
    fn only_unchanged_test_files_are_replayed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = root.join("test_sample.py");
        std::fs::write(&path, "").unwrap();
        write_script(
            root,
            "python3",
            "#!/bin/sh\n[ \"$*\" = '-m pytest -q -- test_sample.py::test_failure' ] || exit 3\nprintf 'replayed\\n' >> attempts\n",
        );
        let mut environment = Command::new("fixture");
        environment.env("PATH", root);
        let step = super::super::step("affected-tests", &["fixture"]);
        let failure = "pytest test_sample.py::test_failure";
        assert!(!replay(
            root,
            &["test_sample.py".into()],
            &step,
            &environment,
            failure,
            None::<&target::Held>,
        ));
        assert!(!root.join("attempts").exists());
        assert!(replay(
            root,
            &[],
            &step,
            &environment,
            failure,
            None::<&target::Held>
        ));
        assert_eq!(
            std::fs::read_to_string(root.join("attempts")).unwrap(),
            "replayed\n"
        );
    }
}
