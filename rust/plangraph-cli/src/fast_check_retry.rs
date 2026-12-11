//! Replay a named failure once when its source file is outside the checked diff.

use super::{red, target, Step};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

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
