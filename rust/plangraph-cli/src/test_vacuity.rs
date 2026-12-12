//! Compare a committed test at the proposed head and over the comparison base.
use crate::fast_checks::red::RustFailures;
use crate::fast_checks::replay::{base_checkout, git, scrub_test_env};
use pg_worker_core::review_split::valid_diff_path;
use serde_json::json;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};

/// Run an explicit single-test command twice, publishing its discrimination result.
pub fn run(args: &[String]) -> i32 {
    match check(args) {
        Ok(code) => code,
        Err(reason) => {
            eprintln!("test-vacuity: {reason}");
            2
        }
    }
}

/// Pin both commits, overlay the committed test at base, and classify the two executions.
fn check(args: &[String]) -> Result<i32, String> {
    let (mutation, args) = match args {
        [option, args @ ..] if option == "--mutation" => (true, args),
        _ => (false, args),
    };
    let [base, head, test, separator, command, rest @ ..] = args else {
        return Err(
            "usage: plangraph test-vacuity [--mutation] BASE HEAD TEST_FILE -- COMMAND [ARG...]"
                .into(),
        );
    };
    if separator != "--" || !valid_diff_path(test) {
        return Err("expected a repository-relative test file followed by -- COMMAND".into());
    }
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let top = git(&cwd, &["rev-parse", "--show-toplevel"])?;
    let root = Path::new(top.trim_end_matches(['\r', '\n']));
    let resolve = |reference: &str| {
        git(
            root,
            &[
                "rev-parse",
                "--verify",
                "--end-of-options",
                &format!("{reference}^{{commit}}"),
            ],
        )
        .map(|sha| sha.trim().to_owned())
    };
    let (base, head) = (resolve(base)?, resolve(head)?);
    let entry = git(root, &["--literal-pathspecs", "ls-tree", &head, "--", test])?;
    if !entry.starts_with("100644 blob ") && !entry.starts_with("100755 blob ") {
        return Err(format!("{test:?} is not a regular file at {head}"));
    }
    let changed = git(
        root,
        &[
            "--literal-pathspecs",
            "diff",
            "--name-only",
            &base,
            &head,
            "--",
            test,
        ],
    )?;
    if changed.is_empty() && !mutation {
        return Err(format!("{test:?} did not change between {base} and {head}"));
    }

    let head_checkout = base_checkout(root, &head)?;
    let head_exit = run_test(head_checkout.path(), command, rest)?;
    let base_exit = if head_exit == Some(0) {
        let base_checkout = base_checkout(root, &base)?;
        git(
            base_checkout.path(),
            &[
                "--literal-pathspecs",
                "restore",
                "--source",
                &head,
                "--worktree",
                "--",
                test,
            ],
        )?;
        run_test(base_checkout.path(), command, rest)?
    } else {
        None
    };
    let (code, result) = match (head_exit, base_exit) {
        (Some(0), Some(0)) => (1, "vacuous"),
        (Some(0), Some(1)) => (0, "discriminates"),
        _ => (2, "inconclusive"),
    };
    println!(
        "{}",
        json!({"base":base, "head":head, "test_file":test, "head_exit":head_exit,
            "base_exit":base_exit, "mutation":mutation, "result":result})
    );
    Ok(code)
}

/// Execute the exact test argv without a shell, normalizing Cargo assertion statuses.
fn run_test(root: &Path, executable: &str, args: &[String]) -> Result<Option<i32>, String> {
    let cargo_test = Path::new(executable)
        .file_stem()
        .is_some_and(|stem| stem == "cargo")
        && args.first().is_some_and(|arg| arg == "test");
    let mut command = Command::new(executable);
    command.args(args).current_dir(root).stdin(Stdio::null());
    scrub_test_env(&mut command);
    let error = |error| format!("could not run test: {error}");
    if !cargo_test {
        return command
            .stdout(Stdio::from(std::io::stderr()))
            .status()
            .map(|status| status.code())
            .map_err(error);
    }
    let mut child = command.stdout(Stdio::piped()).spawn().map_err(error)?;
    let mut stdout = BufReader::new(child.stdout.take().expect("piped Cargo output"));
    let mut output = std::io::stderr().lock();
    let mut findings = RustFailures::default();
    let mut line = Vec::new();
    let observed = (|| -> std::io::Result<()> {
        while stdout.read_until(b'\n', &mut line)? != 0 {
            output.write_all(&line)?;
            findings.observe(&String::from_utf8_lossy(&line));
            line.clear();
        }
        Ok(())
    })();
    if let Err(failed) = observed {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error(failed));
    }
    let exit = child.wait().map_err(error)?.code();
    Ok(rust_test_exit(exit, &findings))
}

/// Require observed execution or an assertion failure before interpreting a Cargo status.
fn rust_test_exit(exit: Option<i32>, findings: &RustFailures) -> Option<i32> {
    match exit {
        Some(0) if findings.positive => Some(0),
        Some(101) if findings.groups.iter().any(|group| !group.is_empty()) => Some(1),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cargo_test_status_requires_observed_execution() {
        let mut findings = RustFailures::default();
        assert_eq!(rust_test_exit(Some(0), &findings), None);
        assert_eq!(rust_test_exit(Some(101), &findings), None);
        findings.observe("test regression ... FAILED");
        findings.observe("test result: FAILED. 0 passed; 1 failed;");
        assert_eq!(rust_test_exit(Some(101), &findings), Some(1));
        findings.observe("test result: ok. 1 passed; 0 failed;");
        assert_eq!(rust_test_exit(Some(0), &findings), Some(0));
    }
}
