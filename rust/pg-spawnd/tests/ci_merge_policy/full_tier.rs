//! Pin the workflow fields that consume the full-tier selector and install Python packages.

use regex::Regex;
use saphyr::{LoadableYamlNode, Yaml};
use std::collections::BTreeMap;

#[test]
fn fixround_python_artifact_uploads_can_be_retried() {
    let workflow = include_str!("../../../../.github/workflows/tests.yml");
    let documents = Yaml::load_from_str(workflow).unwrap();
    let jobs = documents[0].as_mapping_get("jobs").unwrap();
    for (job, artifact) in [
        ("pytest", "pytest-shard-telemetry-${{ matrix.shard }}"),
        ("postgres-fixtures", "postgres-fixtures"),
    ] {
        let steps = jobs
            .as_mapping_get(job)
            .unwrap()
            .as_mapping_get("steps")
            .unwrap();
        let conf = steps
            .as_sequence()
            .unwrap()
            .iter()
            .filter(|step| {
                step.as_mapping_get("uses").and_then(Yaml::as_str)
                    == Some("actions/upload-artifact@v4")
            })
            .filter_map(|step| step.as_mapping_get("with"))
            .find(|conf| conf.as_mapping_get("name").and_then(Yaml::as_str) == Some(artifact))
            .unwrap();
        assert_eq!(
            conf.as_mapping_get("overwrite").and_then(Yaml::as_bool),
            Some(true),
            "{artifact}"
        );
    }
}

/// Read the committed backend inputs and ignore dirty and untracked files in the checkout.
#[test]
fn fixround_postgres_entry_selection_excludes_sqlite_only_imports() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    std::fs::create_dir(root.join("tests")).unwrap();
    for (name, source) in [
        (
            "test_sqlite.py",
            "import sqlite3\nfrom plangraph.keeper import db\n",
        ),
        ("test_postgres.py", "from plangraph.keeper import db\n"),
    ] {
        std::fs::write(root.join("tests").join(name), source).unwrap();
    }
    let git = |args: &[&str]| {
        let output = pg_worker_core::git_test_support::command(root)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-q"]);
    git(&["add", "."]);
    git(&["commit", "-qm", "test inputs"]);
    std::fs::write(root.join("tests/test_postgres.py"), "import sqlite3\n").unwrap();
    std::fs::write(
        root.join("tests/test_untracked.py"),
        "import plangraph.keeper\n",
    )
    .unwrap();
    let script = super::root().join("tools/merge_batch_plan.py");
    let cli = super::test_python::cargo_binary("plangraph")
        .expect("the workspace fixture build must include plangraph");
    let mut replay = super::test_python::command();
    replay
        .arg(script)
        .env_remove("PLANGRAPH_CI_BIN")
        .env("PLANGRAPH_BIN", cli);
    let head = git(&["rev-parse", "HEAD"]);
    let spawner = std::process::Command::new(env!("CARGO_BIN_EXE_pg-spawnd"));
    for mut command in [replay, spawner] {
        let output = command
            .args(["postgres-tests", &head])
            .current_dir(root)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{command:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let selected: Vec<String> = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(selected, ["tests/test_postgres.py"], "{command:?}");
    }
}

/// Both full Python jobs must expose the staged CLIs to the ready, train and policy fixtures.
#[cfg(target_os = "linux")]
#[test]
fn python_fixtures_use_the_staged_checkout_cli() {
    let action = include_str!("../../../../.github/actions/fleet-helper/action.yml");
    let documents = Yaml::load_from_str(action).unwrap();
    let mut expose = None;
    visit_fields(&documents[0], "", &mut |path, text| {
        if path == "/runs/steps/Expose the fleet helper/run" {
            expose = Some(text.to_owned());
        }
    });
    let temp = tempfile::tempdir().unwrap();
    let staged = temp.path().join("fleet-helper");
    std::fs::create_dir(&staged).unwrap();
    for name in ["plangraph", "pg-spawnd", "pg-policy"] {
        pg_worker_core::executable_test_support::write_private_executable(
            staged.join(name),
            "#!/bin/sh\nexit 0\n",
        );
    }
    let env_file = temp.path().join("env");
    let output = std::process::Command::new("bash")
        .args(["-c", &expose.expect("fleet helper expose step")])
        .env("SHARED_HELPER_READY", "true")
        .env("RUNNER_TEMP", temp.path())
        .env("GITHUB_ENV", &env_file)
        .env("GITHUB_PATH", temp.path().join("path"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let exports = std::fs::read_to_string(env_file).unwrap();
    for (variable, binary) in [
        ("PLANGRAPH_CI_BIN", "plangraph"),
        ("PLANGRAPH_TEST_CLI", "plangraph"),
        ("PG_CHANGELOG_DOCS_BIN", "pg-policy"),
    ] {
        assert!(
            exports
                .lines()
                .any(|line| line == format!("{variable}={}", staged.join(binary).display())),
            "{exports}"
        );
    }
}

/// Visit scalar fields with their job and step names.
fn visit_fields(node: &Yaml<'_>, path: &str, visit: &mut impl FnMut(&str, &str)) {
    if let Some(fields) = node.as_mapping() {
        for (key, child) in fields {
            let key = key.as_str().expect("workflow field name");
            visit_fields(child, &format!("{path}/{key}"), visit);
        }
    } else if let Some(entries) = node.as_sequence() {
        for (index, child) in entries.iter().enumerate() {
            let index = index.to_string();
            let name = child
                .as_mapping_get("name")
                .or_else(|| child.as_mapping_get("uses"))
                .and_then(Yaml::as_str)
                .unwrap_or(&index);
            visit_fields(child, &format!("{path}/{name}"), visit);
        }
    } else if let Some(text) = node.as_str() {
        visit(path, text);
    }
}

/// Visit the workflow's job fields.
fn visit_jobs(workflow: &str, mut visit: impl FnMut(&str, &str)) {
    let documents = Yaml::load_from_str(workflow).expect("parse tests workflow");
    let jobs = documents[0]
        .as_mapping_get("jobs")
        .and_then(Yaml::as_mapping)
        .expect("workflow jobs");
    for (name, job) in jobs {
        let name = name.as_str().expect("workflow job name");
        visit_fields(job, name, &mut visit);
    }
}

/// Check the full-tier selector's consumers apart from the separately tested aggregate gate.
pub(super) fn assert_selector_consumers(workflow: &str) {
    let mut actual = BTreeMap::new();
    visit_jobs(workflow, |path, text| {
        let count = text.matches("needs.select.outputs.full").count();
        if count != 0 && !path.starts_with("ci-gate/") {
            *actual.entry(path.to_owned()).or_default() += count;
        }
    });
    let expected = BTreeMap::from([
        "helper/if",
        "new-code-lang/steps/actions/cache/restore@v4/if",
        "new-code-lang/steps/Require MIGRATION on a keeper schema rise/if",
        "pytest/strategy/matrix/include",
        "pytest/steps/Check nonempty selection/with/command",
        "pytest/steps/Fleet projection helper/with/shared",
        "pytest/steps/pytest (affected_tests.py run)/with/command",
        "pytest/steps/Upload general Python per-test durations/if",
        "pytest-postgres/strategy/matrix/include",
        "pytest-postgres/steps/Check nonempty collection/with/command",
        "pytest-postgres/steps/Fleet projection helper/with/shared",
        "pytest-postgres/steps/pytest (affected_tests.py run, contract suite + keeper storage tests on Postgres)/with/command",
        "pytest-postgres/steps/Upload Postgres per-test durations/if",
        "rust-test/steps/Report Rust tests nearing their timeout/if",
        "rust-test/steps/Upload Rust timeout advisories/if",
    ].map(|path| (path.to_owned(), 1)));
    assert_eq!(actual, expected, "full-tier selector consumers");
}

/// Require exactly one install from the shared hashed lockfile in each job that needs it.
pub(super) fn assert_dependency_installs(workflow: &str) {
    let wrap = Regex::new(r"\\\r?\n[\t ]*").unwrap();
    let install = Regex::new(r"(?m)\bpip3?[\t ]+install[\t ]+(.+)").unwrap();
    let mut actual = BTreeMap::<String, Vec<String>>::new();
    visit_jobs(workflow, |path, text| {
        let text = wrap.replace_all(text, " ");
        for command in install.captures_iter(&text) {
            actual
                .entry(path.to_owned())
                .or_default()
                .push(command[1].trim().to_owned());
        }
    });
    let install_options = "--quiet --require-hashes --only-binary=:all: -r";
    let lock = format!("{install_options} requirements-ci.txt");
    let mut expected = BTreeMap::from(["browser", "pytest", "pytest-postgres"].map(|job| {
        (
            format!("{job}/steps/Install test deps/with/command"),
            vec![lock.clone()],
        )
    }));
    expected.insert(
        "readme-clean/steps/Run README 15-minute path in a clean Python 3.12 container/run"
            .to_owned(),
        vec![lock],
    );
    for job in ["rust", "rust-test"] {
        expected.insert(
            format!(
                "{job}/steps/Install pinned Python dependencies for Rust integration tests/run"
            ),
            vec![format!("{install_options} ../requirements-ci.txt")],
        );
    }
    expected.insert(
        "rust-windows/steps/Install pinned Python dependencies for Windows Rust tests/run".into(),
        vec![format!("{install_options} ../requirements-ci.txt")],
    );
    assert_eq!(
        actual, expected,
        "Python dependency installs by workflow field"
    );
}

/// Stage the artifact from the same Cargo target that built it, even on a configured runner.
#[cfg(target_os = "linux")]
#[test]
fn shared_python_helper_stages_the_configured_cargo_artifact() {
    let root = super::root();
    let workflow = std::fs::read_to_string(root.join(".github/workflows/tests.yml")).unwrap();
    let mut stage = None;
    let mut build = None;
    visit_jobs(&workflow, |path, command| {
        if path == "helper/steps/Stage the helper with its tree id/run" {
            stage = Some(command.to_owned());
        }
        if path == "helper/steps/Build Rust CLIs for Python integration tests/with/command" {
            build = Some(command.to_owned());
        }
    });
    let build = build.expect("helper artifact build step");
    assert!(build.contains("-p pg-policy"));
    assert!(build.contains("--bin pg-policy"));

    let temp = tempfile::tempdir().unwrap();
    let target = temp.path().join("configured target");
    let release = target.join("release");
    std::fs::create_dir(&target).unwrap();
    std::fs::create_dir(&release).unwrap();
    let artifacts = [
        ("pg-spawnd", b"spawner artifact".as_slice()),
        ("plangraph", b"keeper CLI artifact".as_slice()),
        (
            "pg-policy",
            b"changelog and docs policy artifact".as_slice(),
        ),
    ];
    for (binary, contents) in artifacts {
        std::fs::write(release.join(binary), contents).unwrap();
    }

    let output = std::process::Command::new("bash")
        .args(["-c", &stage.expect("helper artifact staging step")])
        .current_dir(&root)
        .env("CARGO_TARGET_DIR", &target)
        .env("RUNNER_TEMP", temp.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let staged = temp.path().join("fleet-helper");
    for (binary, contents) in artifacts {
        assert_eq!(std::fs::read(staged.join(binary)).unwrap(), contents);
    }
    let tree = std::process::Command::new("git")
        .args(["rev-parse", "HEAD^{tree}"])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(tree.status.success());
    assert_eq!(std::fs::read(staged.join("tree")).unwrap(), tree.stdout);
}

/// Build the Postgres fixtures together and execute only their selected test targets.
#[test]
fn postgres_archive_limits_shards_to_integration_and_lifecycle_tests() {
    let workflow =
        std::fs::read_to_string(super::root().join(".github/workflows/tests.yml")).unwrap();
    let mut fields = BTreeMap::new();
    visit_jobs(&workflow, |path, text| {
        fields.insert(path.to_owned(), text.to_owned());
    });
    let command = &fields["postgres-fixtures/steps/Build PostgreSQL fixtures/with/command"];
    assert_eq!(
        command.matches("cargo nextest archive").count(),
        1,
        "{command}"
    );
    for argument in [
        "-p plangraph-cli",
        "-p pg-spawnd",
        "--test landing_stages",
        "--test landing_consumed",
        "--test landing_report",
        "--test landing_settlement",
        "--test keeper_define_check",
        "--test keeper_priority_range",
        "--test host_link_bridge",
        "--test hand_run",
    ] {
        assert!(command.contains(argument), "{argument}: {command}");
    }
    assert_eq!(fields["pytest-postgres/needs/1"], "postgres-fixtures");
    assert_eq!(fields["postgres-fixtures/if"], fields["pytest-postgres/if"]);
    for (step, shard, seconds, package) in [
        ("Keeper", "0", "705", "plangraph-cli"),
        ("Spawner", "1", "585", "pg-spawnd"),
    ] {
        let path = format!("pytest-postgres/steps/{step} integration fixture on PostgreSQL");
        assert_eq!(
            fields[&format!("{path}/if")],
            format!("matrix.shard == {shard}")
        );
        assert_eq!(fields[&format!("{path}/with/seconds")], seconds);
        let command = &fields[&format!("{path}/with/command")];
        for argument in [
            "export PLANGRAPH_TEST_PG_DSN=\"${PG_DSN:?PostgreSQL fixture DSN is required}\"",
            "export PATH=\"$PWD/target/debug:$PATH\"",
            "cargo nextest run",
            "--archive-file",
            &format!("package({package})"),
            "kind(test)",
        ] {
            assert!(command.contains(argument), "{argument}: {command}");
        }
    }
    assert!(command.contains("--lib"));
    let spawner =
        &fields["pytest-postgres/steps/Spawner integration fixture on PostgreSQL/with/command"];
    let keeper =
        &fields["pytest-postgres/steps/Keeper integration fixture on PostgreSQL/with/command"];
    assert!(
        keeper.contains("kind(test) & (package(plangraph-cli) | binary(=keeper_placement_report))")
    );
    assert!(spawner.contains("(package(pg-spawnd) & kind(test))"));
    assert!(command.contains("--bin pg-spawnd"));
    assert!(spawner.contains(
        "(package(pg-spawnd) & kind(bin) & test(=review_retry::cargo_tests::postgres_review_checkout_lifecycle))"
    ));
    assert!(spawner.contains("(package(pg-worker-core) & kind(lib) & ("));
    for regression in [
        "postgres_tracks_creation",
        "registry_waits_past_sql_timeouts",
        "postgres_ends_a_checkout",
    ] {
        assert!(spawner.contains(regression), "{regression}: {spawner}");
    }
}

/// The spawner shard runs all archived work-copy fixtures against the Postgres service.
#[test]
fn work_copy_regressions_use_the_postgres_service() {
    let workflow = include_str!("../../../../.github/workflows/tests.yml");
    let prefix = "pytest-postgres/steps/Spawner integration fixture on PostgreSQL";
    let mut fields = BTreeMap::new();
    visit_jobs(workflow, |path, text| {
        if path.starts_with(prefix) {
            fields.insert(path.to_owned(), text.to_owned());
        }
    });
    assert_eq!(fields[&format!("{prefix}/if")], "matrix.shard == 1");
    let command = &fields[&format!("{prefix}/with/command")];
    for argument in [
        "export PLANGRAPH_TEST_WORK_COPY_DSN=\"$PG_DSN\"",
        "--no-tests=fail",
        "package(pg-worker-core)",
        "test(=work_copies::store::alpha_regression_registry_waits_past_sql_timeouts_for_checkout_lock)",
        "test(=work_copies::tests::postgres_tracks_creation_use_removal_and_vanishing_across_connections)",
        "test(=work_copies::tests::round2_postgres_ends_a_checkout_with_unborn_head)",
    ] {
        assert!(command.contains(argument), "{argument}: {command}");
    }
}
