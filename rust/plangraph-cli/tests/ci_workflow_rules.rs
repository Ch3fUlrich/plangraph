//! Rules over .github/workflows/tests.yml and the CI actions. They are the rules that used to be pinned by Python
//! tests (job names, the Rust job steps, the toolchain pin, the runner expressions, the Windows commands), written
//! against the real files.
use regex::Regex;
use saphyr::{LoadableYamlNode, Scalar, Yaml};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
#[path = "ci_workflow_rules/pytest_selection.rs"]
mod pytest_selection;
fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn json_of(node: &Yaml) -> Value {
    match node {
        Yaml::Value(Scalar::String(s)) => json!(s.to_string()),
        Yaml::Value(Scalar::Integer(i)) => json!(i),
        Yaml::Value(Scalar::FloatingPoint(f)) => json!(f64::from(*f)),
        Yaml::Value(Scalar::Boolean(b)) => json!(b),
        Yaml::Sequence(items) => Value::Array(items.iter().map(json_of).collect()),
        Yaml::Mapping(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                let key = match k {
                    Yaml::Value(Scalar::String(s)) => s.to_string(),
                    other => format!("{other:?}"),
                };
                out.insert(key, json_of(v));
            }
            Value::Object(out)
        }
        _ => Value::Null,
    }
}

fn load(path: &str) -> Value {
    let text = std::fs::read_to_string(root().join(path)).unwrap_or_else(|e| panic!("{path}: {e}"));
    let docs = Yaml::load_from_str(&text).unwrap_or_else(|e| panic!("{path}: {e}"));
    json_of(&docs[0])
}

fn workflow() -> Value {
    load(".github/workflows/tests.yml")
}

fn jobs(workflow: &Value) -> &Map<String, Value> {
    workflow["jobs"].as_object().expect("jobs")
}

fn steps(job: &Value) -> Vec<&Value> {
    job["steps"]
        .as_array()
        .map(|s| s.iter().collect())
        .unwrap_or_default()
}

fn needs(workflow: &Value, job: &str) -> Vec<String> {
    workflow["jobs"][job]["needs"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// The `"key": "value"` pairs of a dict literal of tools/merge_batch_land.py.
fn python_table(name: &str) -> Vec<(String, String)> {
    let text = std::fs::read_to_string(root().join("tools/merge_batch_land.py")).unwrap();
    let start = text
        .find(&format!("{name} = {{"))
        .unwrap_or_else(|| panic!("{name}"));
    let block = &text[start..start + text[start..].find("\n}").unwrap()];
    Regex::new(r#""([a-z-]+)":\s*"([^"]+)""#)
        .unwrap()
        .captures_iter(block)
        .map(|c| (c[1].to_owned(), c[2].to_owned()))
        .collect()
}

#[test]
fn every_job_has_a_distinct_name_and_every_pinned_name_exists() {
    let wf = workflow();
    let all = jobs(&wf);
    let expression = Regex::new(r"\$\{\{.*?\}\}").unwrap();
    let partition =
        Regex::new(r"\$\{\{ matrix\.partition == 1 && '([^']+)' \|\| '([^']+)' \}\}").unwrap();
    let mut names = HashSet::new();
    let mut pinned: HashMap<_, _> = python_table("JOB_DISPLAY").into_iter().collect();
    for (id, job) in all {
        let name = job["name"].as_str().unwrap_or("");
        assert!(!name.trim().is_empty(), "{id} has no display name");
        let display = if id == "rust-worker" {
            assert!(partition.is_match(name), "{id}: {name}");
            let second = partition.replace(name, "$2");
            assert!(names.insert(second.into_owned()), "{id}: {name}");
            partition.replace(name, "$1")
        } else {
            name.into()
        };
        if let Some(pin) = pinned.remove(id).filter(|_| id != "ci-gate") {
            assert_eq!(display, pin, "{id}");
        }
        assert!(
            names.insert(expression.replace_all(display.trim(), "N").into_owned()),
            "duplicate name: {display}"
        );
    }
    assert!(pinned.is_empty(), "pinned jobs missing: {pinned:?}");
    assert_eq!(wf["jobs"]["ci-gate"]["if"], json!("${{ always() }}"));
    for (id, prefix) in python_table("SHARD_DISPLAY") {
        let name = all
            .get(&id)
            .unwrap_or_else(|| panic!("SHARD_DISPLAY names {id}"))["name"]
            .as_str()
            .unwrap();
        assert!(
            name.starts_with(&format!("{prefix} (shard ")),
            "{id}: {name}"
        );
    }
}

#[test]
fn every_job_is_in_the_needs_of_ci_gate_except_the_optional_one() {
    let wf = workflow();
    let gate = needs(&wf, "ci-gate");
    for id in jobs(&wf).keys() {
        // The README container job needs Docker Hub and PyPI: no landing requirement (OPTIONAL_JOBS).
        if id != "ci-gate" && id != "readme-clean" {
            assert!(gate.contains(id), "{id} is not in the needs of ci-gate");
        }
    }
    for id in &gate {
        assert!(
            wf["jobs"].get(id).is_some(),
            "ci-gate needs {id}, which is no job"
        );
    }
}

fn packages_of(script: &str, listed: &str) -> String {
    let first = script.lines().next().unwrap();
    let out = Command::new("bash")
        .args([
            "-c",
            &format!("{first}\nprintf \"%s|\" \"${{packages[@]}}\""),
        ])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("RUST_PACKAGES", listed)
        .output()
        .unwrap();
    assert!(out.status.success());
    String::from_utf8(out.stdout).unwrap()
}

fn step_named<'a>(job: &'a Value, name: &str) -> Option<&'a Value> {
    steps(job).into_iter().find(|s| s["name"] == json!(name))
}

#[test]
fn rust_jobs_test_the_selected_crates_and_the_whole_workspace_without_a_list() {
    let wf = workflow();
    assert_eq!(
        wf["jobs"]["select"]["outputs"]["rust-packages"],
        json!("${{ steps.sel.outputs.rust-packages }}")
    );
    let gate = needs(&wf, "ci-gate");
    // The archive step of the job rust, and the clippy step of some job that ci-gate needs.
    let archive =
        step_named(&wf["jobs"]["rust"], "cargo nextest archive").expect("archive step in rust");
    let clippy = gate
        .iter()
        .filter_map(|id| step_named(&wf["jobs"][id.as_str()], "cargo clippy"))
        .find(|s| {
            s["run"]
                .as_str()
                .unwrap_or("")
                .contains("--all-targets -- -D warnings")
        })
        .expect("a job in ci-gate's needs runs cargo clippy -D warnings");
    for (step, cargo) in [
        (clippy, "cargo clippy \"${packages[@]}\" --all-targets"),
        (
            archive,
            "cargo nextest archive --profile ci \"${packages[@]}\"",
        ),
    ] {
        assert_eq!(
            step["env"]["RUST_PACKAGES"],
            json!("${{ needs.select.outputs.rust-packages }}")
        );
        let run = step["run"].as_str().unwrap();
        assert!(run.contains(cargo), "{cargo}");
        assert_eq!(packages_of(run, ""), "|");
        assert_eq!(packages_of(run, "a b"), "-p|a|-p|b|");
    }
    // Both Windows legs: each crate runs when the selection names it or names no crates.
    for (job, crate_name) in [
        ("rust-windows", "pg-spawnd"),
        ("rust-windows-core", "pg-worker-core"),
    ] {
        let step = step_named(&wf["jobs"][job], &format!("cargo test -p {crate_name}"))
            .unwrap_or_else(|| panic!("{job} lacks the step for {crate_name}"));
        let cond = step["if"].as_str().unwrap();
        assert!(
            cond.contains("needs.select.outputs.rust-packages == '' ||"),
            "{cond}"
        );
        assert!(cond.contains(&format!("' {crate_name} '")), "{cond}");
        assert!(
            cond.starts_with("needs.") || cond.starts_with("${{ !cancelled() && ("),
            "{cond}"
        );
        assert!(step["run"].as_str().unwrap().contains("--no-fail-fast"));
    }
}

fn cargo_commands(job: &Value) -> Vec<String> {
    let mut out = vec![];
    for step in steps(job) {
        for line in step["run"].as_str().unwrap_or("").lines() {
            if line.trim_start().starts_with("cargo test ") {
                out.push(line.trim().to_owned());
            }
        }
    }
    out
}

#[test]
fn the_windows_legs_together_run_the_two_crates_of_the_windows_selection() {
    let wf = workflow();
    let mut all = cargo_commands(&wf["jobs"]["rust-windows"]);
    all.extend(cargo_commands(&wf["jobs"]["rust-windows-core"]));
    assert_eq!(
        all,
        [
            "cargo test -p pg-spawnd --no-fail-fast",
            "cargo test --locked -p plangraph-cli --test setup_contract --no-fail-fast",
            "cargo test -p pg-worker-core --no-fail-fast"
        ]
    );
}

fn ci_files() -> Vec<PathBuf> {
    let mut out = vec![];
    for dir in [".github/workflows", ".github/actions"] {
        let mut stack = vec![root().join(dir)];
        while let Some(d) = stack.pop() {
            for entry in std::fs::read_dir(&d).unwrap() {
                let p = entry.unwrap().path();
                if p.is_dir() {
                    stack.push(p);
                } else if matches!(p.extension().and_then(|e| e.to_str()), Some("yml" | "yaml")) {
                    out.push(p);
                }
            }
        }
    }
    out
}

fn check_no_toolchain_env(owner: &Value, name: &str) {
    if let Some(env) = owner["env"].as_object() {
        assert!(
            env.keys()
                .all(|k| !k.eq_ignore_ascii_case("RUSTUP_TOOLCHAIN")),
            "{name}"
        );
    }
}

const SETUP: &str = "./.github/actions/setup-rust";

/// One step list: only the shared installer installs Rust, no step selects a toolchain by hand.
fn check_steps(list: &[&Value], name: &str, shared_installer: bool) -> bool {
    let bypass = Regex::new(
        r"(?i)\brustup\s+(?:toolchain|install|update|default|override|run)\b|\brustup-init\b|\bsh\.rustup\.rs\b|--default-toolchain\b|\bcargo\s+\+\S+|\bRUSTUP_TOOLCHAIN\b",
    )
    .unwrap();
    let pinned = Regex::new(r"^dtolnay/rust-toolchain@[0-9a-f]{40}$").unwrap();
    let installer = Regex::new(r"(?i)rust|toolchain").unwrap();
    let mut installs = false;
    for step in list {
        check_no_toolchain_env(step, name);
        let uses = step["uses"].as_str().unwrap_or("");
        if installer.is_match(uses) {
            assert!(
                uses == SETUP || (shared_installer && pinned.is_match(uses)),
                "{name}: {uses}"
            );
        }
        assert!(
            !bypass.is_match(step["run"].as_str().unwrap_or("")),
            "{name}: {step}"
        );
        if uses == SETUP {
            let with = step["with"].as_object().cloned().unwrap_or_default();
            assert!(
                with.keys().all(|k| k == "components" || k == "targets"),
                "{name}"
            );
            installs = true;
        }
    }
    installs
}

#[test]
fn every_ci_file_uses_the_shared_rust_toolchain_installer_and_every_cargo_job_installs_it() {
    let cargo = Regex::new(r"\bcargo\b").unwrap();
    for path in ci_files() {
        let name = path.strip_prefix(root()).unwrap().display().to_string();
        let doc = load(&name);
        check_no_toolchain_env(&doc, &name);
        if let Some(all) = doc["jobs"].as_object() {
            for (id, job) in all {
                let label = format!("{name}:{id}");
                check_no_toolchain_env(job, &label);
                for key in ["container", "services"] {
                    if let Some(map) = job[key].as_object() {
                        if key == "container" {
                            check_no_toolchain_env(&job[key], &label);
                        } else {
                            map.values().for_each(|s| check_no_toolchain_env(s, &label));
                        }
                    }
                }
                let list = steps(job);
                let installs = check_steps(&list, &label, false);
                // A job that runs cargo, itself or through the action that builds the fleet helper, installs the pin.
                // ci-gate runs only the migration and go-verify commands, which read rust-toolchain.toml.
                let runs_cargo = list.iter().any(|s| {
                    cargo.is_match(s["run"].as_str().unwrap_or(""))
                        || cargo.is_match(s["with"]["command"].as_str().unwrap_or(""))
                        || s["uses"] == json!("./.github/actions/fleet-helper")
                });
                if runs_cargo && id != "ci-gate" {
                    assert!(installs, "{label} runs cargo without the shared installer");
                }
            }
        } else if doc["runs"]["steps"].is_array() {
            let list = steps(&doc["runs"]);
            let shared = path.parent().unwrap() == root().join(".github/actions/setup-rust");
            check_steps(&list, &name, shared);
        }
    }
}

const FORK_GUARD: &str = "(github.event_name != 'pull_request' || github.event.pull_request.head.repo.full_name == github.repository)";

#[test]
fn only_the_expected_jobs_may_run_on_a_workstation_runner() {
    let linux =
        format!("vars.CI_SELF_HOSTED == '1' && vars.CI_LINUX_RUNNER_LABELS != '' && {FORK_GUARD}");
    let win = format!(
        "vars.CI_SELF_HOSTED_WIN == '1' && vars.CI_WIN_RUNNER_LABELS != '' && {FORK_GUARD}"
    );
    let expected = [
        "pytest",
        "rust",
        "rust-lint",
        "rust-cross",
        "rust-test",
        "rust-worker",
        "rust-spike",
        "rust-windows",
        "rust-windows-core",
    ];
    let wf = workflow();
    let mut seen = vec![];
    for (id, job) in jobs(&wf) {
        let runner = job["runs-on"].as_str().unwrap();
        if expected.contains(&id.as_str()) {
            seen.push(id.as_str());
            let windows = id.starts_with("rust-windows");
            let (cond, labels, fallback) = if windows {
                (&win, "CI_WIN_RUNNER_LABELS", "windows-latest")
            } else {
                (&linux, "CI_LINUX_RUNNER_LABELS", "ubuntu-24.04")
            };
            assert_eq!(
                runner,
                format!("${{{{ {cond} && fromJSON(vars.{labels}) || '{fallback}' }}}}"),
                "{id}"
            );
        } else {
            assert_eq!(runner, "ubuntu-24.04", "{id}");
        }
    }
    seen.sort();
    let mut want = expected.to_vec();
    want.sort();
    assert_eq!(seen, want);
}
