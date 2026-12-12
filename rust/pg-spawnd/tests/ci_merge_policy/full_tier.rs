//! Pin the workflow fields that consume the full-tier selector and install Python packages.

use regex::Regex;
use saphyr::{LoadableYamlNode, Yaml};
use std::collections::BTreeMap;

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

/// Require exactly one hashed lockfile install in each Python job that installs dependencies.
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
    let lock = "--quiet --require-hashes --only-binary=:all: -r requirements-ci.txt";
    let mut expected = BTreeMap::from(["browser", "pytest", "pytest-postgres"].map(|job| {
        (
            format!("{job}/steps/Install test deps/with/command"),
            vec![lock.to_owned()],
        )
    }));
    expected.insert(
        "readme-clean/steps/Run README 15-minute path in a clean Python 3.12 container/run"
            .to_owned(),
        vec![lock.to_owned()],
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
    visit_jobs(&workflow, |path, command| {
        if path == "helper/steps/Stage the helper with its tree id/run" {
            stage = Some(command.to_owned());
        }
    });

    let temp = tempfile::tempdir().unwrap();
    let target = temp.path().join("configured target");
    let release = target.join("release");
    std::fs::create_dir(&target).unwrap();
    std::fs::create_dir(&release).unwrap();
    std::fs::write(release.join("pg-spawnd"), b"runner artifact").unwrap();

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
    assert_eq!(
        std::fs::read(staged.join("pg-spawnd")).unwrap(),
        b"runner artifact"
    );
    let tree = std::process::Command::new("git")
        .args(["rev-parse", "HEAD^{tree}"])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(tree.status.success());
    assert_eq!(std::fs::read(staged.join("tree")).unwrap(), tree.stdout);
}
