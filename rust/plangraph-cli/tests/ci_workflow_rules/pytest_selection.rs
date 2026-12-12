#![cfg(unix)]

use super::{root, steps, workflow, Command, Value};

/// Run the actual workflow command with pytest replaced by an argv capture.
fn invocation(job: &Value, full: bool) -> (String, Vec<String>) {
    let steps = steps(job);
    let checkout = steps
        .iter()
        .find(|step| step["uses"] == "actions/checkout@v4")
        .expect("checkout for the affected test range");
    assert_eq!(checkout["with"]["fetch-depth"], 0);
    let command = steps
        .iter()
        .find(|step| {
            step["name"]
                .as_str()
                .is_some_and(|s| s.starts_with("pytest ("))
        })
        .expect("pytest step")["with"]["command"]
        .as_str()
        .expect("pytest command");
    assert!(!command.contains("pull_request"));
    let command = command.replace("${{ needs.select.outputs.full }}", &full.to_string());
    let output = Command::new("bash")
        .args([
            "-ec",
            &format!("python() {{ printf '%s\\n' \"${{PYTEST_ADDOPTS-}}\" \"$@\"; }}\n{command}"),
        ])
        .current_dir(root())
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("BASE_SHA", "fixture-base")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let mut lines = stdout.lines();
    let options = lines.next().expect("pytest options").to_owned();
    (options, lines.map(str::to_owned).collect())
}

/// Every CI event uses affected selection unless the selector explicitly requests a full run.
#[test]
fn test_ci_uses_affected_on_every_non_full_event_and_has_no_nightly_full_run() {
    let wf = workflow();
    assert!(wf["on"].is_object());
    assert!(wf["on"].get("schedule").is_none());
    let general = &wf["jobs"]["pytest"];
    let postgres = &wf["jobs"]["pytest-postgres"];
    let general_test = "tests/test_split_ci_test_affected_tests.py";
    let keeper_tests = [
        "tests/test_keeper_pg_unit.py",
        "tests/test_keeper_pg_parity.py",
        "tests/test_keeper_pg_copy.py",
        "tests/test_projector_ddl.py",
        "tests/test_worker_claim.py",
        "tests/test_claim_parity_dispatch.py",
        "tests/test_go_row_check.py",
    ];
    let base = ["tools/affected_tests.py", "--base", "fixture-base"];
    let run = ["--run", "-n", "auto", "--maxfail", "10"];

    let (options, args) = invocation(general, false);
    assert!(options.is_empty());
    assert_eq!(args[..3], base);
    assert_eq!(
        args[3..8],
        [
            "--local",
            "--files-only",
            "--keep-local-bound",
            "--skip-postgres",
            "--within"
        ]
    );
    assert!(args.iter().any(|arg| arg == general_test));
    assert!(keeper_tests
        .iter()
        .all(|test| !args.iter().any(|arg| arg == test)));
    assert_eq!(args[args.len() - run.len()..], run);

    let (options, args) = invocation(general, true);
    let expected = base
        .into_iter()
        .chain(["--full"])
        .chain(run)
        .chain(["--require-tests"]);
    assert!(args.iter().map(String::as_str).eq(expected));
    assert!(options
        .split_whitespace()
        .any(|arg| arg == "--ignore=tests/contract"));
    for test in keeper_tests {
        assert!(options
            .split_whitespace()
            .any(|arg| arg.strip_prefix("--ignore=") == Some(test)));
    }

    for full in [false, true] {
        let (_, args) = invocation(postgres, full);
        assert_eq!(args[..3], base);
        let request = &args[3..];
        let within = if full {
            assert_eq!(request[0], "--full");
            &request[1..]
        } else {
            request
        };
        assert_eq!(within[..2], ["--within", "tests/contract"]);
        for test in keeper_tests {
            assert!(within.iter().any(|arg| arg == test), "{test}");
        }
        assert!(!within.iter().any(|arg| arg == general_test));
        let tail = run
            .into_iter()
            .chain(full.then_some("--require-tests"))
            .collect::<Vec<_>>();
        assert_eq!(within[within.len() - tail.len()..], tail);
    }
}
