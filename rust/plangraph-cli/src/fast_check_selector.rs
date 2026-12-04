//! Project the checkout selector and its CI jobs into local steps.
use super::{
    gate::{diff_step, SELECTOR},
    output, step, Result, Step,
};
use crate::fast_check_packages::{packages, Package};
use std::path::Path;

const GUARD_TEST: &str = "tests/test_spawner_import_guard.py";

/// fmt and clippy over `lint`, then the tests of `test`, in the workspace of `manifest`; the
/// worker's tests run under the Temporal wrapper. A verb with no package is left out.
fn cargo_steps(label: &str, manifest: &str, lint: &[String], test: &[String]) -> Vec<Step> {
    let mut steps = Vec::new();
    for (verb, names, tail) in [
        ("fmt", lint, &["--", "--check"][..]),
        (
            "clippy",
            lint,
            &["--all-targets", "--", "-D", "warnings"][..],
        ),
        ("test", test, &[][..]),
    ] {
        if names.is_empty() {
            continue;
        }
        let mut args: Vec<String> = ["cargo", verb, "--manifest-path", manifest]
            .map(String::from)
            .into();
        args.extend(names.iter().flat_map(|n| ["-p".to_string(), n.clone()]));
        args.extend(tail.iter().map(|s| (*s).to_string()));
        if verb == "test" && manifest.starts_with("rust/worker/") {
            let mut wrapper: Vec<String> = [
                "cargo",
                "run",
                "--manifest-path",
                "rust/Cargo.toml",
                "-p",
                "pg-spawnd",
                "--bin",
                "ci-temporal",
                "--",
            ]
            .map(String::from)
            .into();
            wrapper.extend(args);
            args = wrapper;
        }
        steps.push(Step {
            label: format!("{label}/{verb}"),
            args,
        });
    }
    steps
}
pub(super) fn plan(root: &Path, base: &str, paths: &[String]) -> Result<(String, Vec<Step>)> {
    let mut selector = vec![
        "python3".into(),
        SELECTOR.into(),
        "select".into(),
        "--files".into(),
    ];
    selector.extend_from_slice(paths);
    let selection = output(root, &selector)?;
    let enabled = |job: &str| {
        selection
            .lines()
            .any(|line| line.trim() == format!("{job}=true"))
    };
    let mut steps = vec![
        step(
            "scrub",
            &[
                "python3",
                "tools/split/scrub_check.py",
                "--base",
                base,
                "--head",
                "HEAD",
                ".",
                "--rules",
                "tools/split/manifest.toml",
                "--rules",
                "tools/split/scrub_ci.toml",
            ],
        ),
        step("file-size", &["python3", "tools/check_file_size.py"]),
        step(
            "new-code-lang",
            &["python3", "tools/check_new_code_lang.py"],
        ),
        step(
            "changelog-docs",
            &["python3", "tools/check_changelog_docs.py"],
        ),
        step(
            "commit-gate",
            &[
                "python3",
                "tools/ci_commit_gate.py",
                "check",
                "--base",
                base,
                "--head",
                "HEAD",
            ],
        ),
        diff_step(base),
    ];
    let python = enabled("pytest") || enabled("pytest-postgres") || enabled("browser");
    let affected = python.then(|| {
        let mut affected = step(
            "affected-tests",
            &[
                "python3",
                "tools/affected_tests.py",
                "--base",
                base,
                "--local",
                "--files-only",
                "--run",
                "--require-tests",
            ],
        );
        for path in paths {
            affected.args.extend(["--changed".into(), path.clone()]);
        }
        affected
    });
    let rust = ["rust", "rust-worker", "rust-spike"]
        .iter()
        .any(|job| enabled(job));
    // The selection decides the guard run and the pg-spawnd prebuild; a checkout without the
    // fleet test and without Rust jobs needs neither.
    let affected_tests: Vec<String> = match &affected {
        Some(affected) if rust || root.join("tests/test_fleet_snapshot.py").is_file() => {
            let mut select = affected.args.clone();
            select.retain(|arg| arg != "--run");
            let selected = output(root, &select)?;
            let plan: serde_json::Value = serde_json::from_str(
                selected
                    .lines()
                    .next()
                    .ok_or("missing affected test plan")?,
            )
            .map_err(|error| error.to_string())?;
            plan["tests"]
                .as_array()
                .ok_or("invalid affected test plan")?
                .iter()
                .filter_map(|path| path.as_str().map(String::from))
                .collect()
        }
        _ => Vec::new(),
    };
    if rust {
        // Reuse the existing guard against pytest dependencies in Rust jobs, once: the
        // affected tests run it when they select it.
        if !affected_tests.iter().any(|t| t == GUARD_TEST) {
            steps.insert(
                0,
                step(
                    "rust-test-env",
                    &["python3", "-m", "pytest", "-q", GUARD_TEST],
                ),
            );
        }
        let mut external_selector = selector[..4].to_vec();
        external_selector.extend(paths.iter().filter(|p| !p.starts_with("rust/")).cloned());
        let external_rust = external_selector.len() > 4
            && output(root, &external_selector)?
                .lines()
                .any(|line| line.trim() == "rust=true");
        let full = enabled("full");
        let mut selected = packages(root, paths, full || external_rust, full)?;
        if enabled("rust-worker") && !selected.iter().any(|p| p.name == "pg-worker") {
            selected.push(Package {
                manifest: "rust/worker/Cargo.toml".into(),
                name: "pg-worker".into(),
                lint: false,
            });
        }
        selected.retain(|p| {
            !(p.manifest.starts_with("rust/worker/") && !enabled("rust-worker")
                || p.manifest.starts_with("rust/spikes/") && !enabled("rust-spike"))
        });
        let (main, own): (Vec<Package>, Vec<Package>) = selected.into_iter().partition(|p| {
            !p.manifest.starts_with("rust/worker/") && !p.manifest.starts_with("rust/spikes/")
        });
        if !main.is_empty() {
            steps.push(step(
                "jail-helper",
                &[
                    "cargo",
                    "build",
                    "--manifest-path",
                    "rust/Cargo.toml",
                    "-p",
                    "pg-jail",
                ],
            ));
        }
        // One cargo call per verb for the whole workspace, as CI runs it: cargo then builds
        // the selected packages in parallel instead of one package after another.
        let names = |lint: bool, set: &[Package]| -> Vec<String> {
            set.iter()
                .filter(|p| p.lint || !lint)
                .map(|p| p.name.clone())
                .collect()
        };
        steps.extend(cargo_steps(
            "rust",
            "rust/Cargo.toml",
            &names(true, &main),
            &names(false, &main),
        ));
        for package in own {
            let lint = if package.lint {
                vec![package.name.clone()]
            } else {
                vec![]
            };
            steps.extend(cargo_steps(
                &package.name,
                &package.manifest,
                &lint,
                std::slice::from_ref(&package.name),
            ));
        }
    }
    if let Some(mut affected) = affected {
        if affected_tests
            .iter()
            .any(|path| path == "tests/test_fleet_snapshot.py")
        {
            // Cargo verifies the sources even when another checkout built the cache last.
            steps.push(step(
                "fleet-spawnd",
                &[
                    "cargo",
                    "build",
                    "--locked",
                    "--manifest-path",
                    "rust/Cargo.toml",
                    "-p",
                    "pg-spawnd",
                    "--bin",
                    "pg-spawnd",
                ],
            ));
            affected.args.push("--fleet-spawnd-prebuilt".into());
        }
        steps.push(affected);
    }
    Ok((selection, steps))
}
