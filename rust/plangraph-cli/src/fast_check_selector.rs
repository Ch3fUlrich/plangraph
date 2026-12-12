//! Project the checkout selector and its CI jobs into local steps.
use super::{
    gate::{diff_step, SELECTOR},
    output, step, Result, Step,
};
use crate::fast_check_packages::{packages, Package};
use std::path::Path;

#[path = "fast_check_affected.rs"]
mod affected_rust;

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
        ("test", test, &["--no-fail-fast"][..]),
    ] {
        if names.is_empty() {
            continue;
        }
        let mut args: Vec<String> = ["cargo", verb, "--manifest-path", manifest]
            .map(String::from)
            .into();
        args.extend(names.iter().flat_map(|n| ["-p".to_string(), n.clone()]));
        args.extend(tail.iter().map(|s| (*s).to_string()));
        if verb == "test" {
            args = test_command(manifest, args);
        }
        steps.push(Step {
            label: format!("{label}/{verb}"),
            args,
        });
    }
    steps
}
/// Wrap worker tests using the same Temporal fixture as the full run.
pub(super) fn test_command(manifest: &str, args: Vec<String>) -> Vec<String> {
    if !manifest.starts_with("rust/worker/") {
        return args;
    }
    [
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
    .into_iter()
    .chain(args)
    .collect()
}

/// Run only named targets or filtered unit tests for every affected package.
fn affected_cargo_steps(root: &Path, paths: &[String], packages: &[Package]) -> Result<Vec<Step>> {
    let references = affected_rust::references(root, paths)?;
    let mut steps = Vec::new();
    for package in packages {
        let owner = package.manifest.trim_end_matches("/Cargo.toml");
        let manifest = if owner.starts_with("rust/worker") && package.name == "pg-worker"
            || owner.starts_with("rust/spikes/")
        {
            package.manifest.as_str()
        } else {
            "rust/Cargo.toml"
        };
        let selection = affected_rust::targets(root, owner, paths.iter().chain(&references));
        let mut cargo = [
            "cargo",
            "test",
            "--manifest-path",
            manifest,
            "-p",
            &package.name,
            "--no-fail-fast",
        ]
        .map(String::from)
        .to_vec();
        if !selection.integration.is_empty() {
            let mut integration = cargo.clone();
            integration.extend(
                selection
                    .integration
                    .iter()
                    .flat_map(|name| ["--test".into(), name.clone()]),
            );
            steps.push(Step {
                label: format!("{}/integration/test", package.name),
                args: test_command(manifest, integration),
            });
        }
        if !selection.unit.is_empty() {
            if root.join(owner).join("src/lib.rs").is_file() {
                cargo.push("--lib".into());
            }
            cargo.extend(["--bins".into(), "--".into()]);
            cargo.extend(selection.unit);
            steps.push(Step {
                label: format!("{}/unit/test", package.name),
                args: test_command(manifest, cargo),
            });
        }
    }
    Ok(steps)
}

/// Print affected Cargo argv for hosted CI, which owns its execution environment.
pub(super) fn print_rust_test_plan(root: &Path, paths: &[String]) -> Result<()> {
    let packages = packages(root, paths, true, false)?;
    let steps = affected_cargo_steps(root, paths, &packages)?;
    let commands = steps.into_iter().map(|step| step.args).collect::<Vec<_>>();
    println!(
        "{}",
        serde_json::to_string(&commands).map_err(|e| e.to_string())?
    );
    Ok(())
}

/// Project checkout selection into repository lint and test steps.
pub(super) fn plan(
    root: &Path,
    base: &str,
    paths: &[String],
    train: bool,
) -> Result<(String, Vec<Step>)> {
    let mut selector = vec![
        "python3".into(),
        SELECTOR.into(),
        "select".into(),
        "--files".into(),
    ];
    selector.extend_from_slice(paths);
    let raw = output(root, &selector)?;
    let requested_full = raw.lines().any(|line| line == "full=true");
    let selection = if train || requested_full {
        let mut qualified = selector[..3].to_vec();
        qualified.push(if train { "--full" } else { "--affected" }.into());
        qualified.extend_from_slice(&selector[3..]);
        if !train {
            eprintln!("full run deferred to the train: shared inputs or unavailable diff");
        }
        output(root, &qualified)?
    } else {
        raw
    };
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
            &[
                "cargo",
                "run",
                "--quiet",
                "--locked",
                "--manifest-path",
                "rust/Cargo.toml",
                "-p",
                "pg-policy",
                "--",
                "--fast-check",
                "--base",
                base,
            ],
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
                "--keep-local-bound",
                "--run",
                "--require-tests",
                "--skip-postgres",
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
        let mut selected = packages(
            root,
            paths,
            full || external_rust || !train,
            full || requested_full,
        )?;
        if enabled("rust-worker") && !selected.iter().any(|p| p.name == "pg-worker") {
            selected.push(Package {
                manifest: "rust/worker/Cargo.toml".into(),
                name: "pg-worker".into(),
                lint: false,
            });
        }
        if train {
            selected.retain(|p| {
                !(p.manifest.starts_with("rust/worker/") && !enabled("rust-worker")
                    || p.manifest.starts_with("rust/spikes/") && !enabled("rust-spike"))
            });
        }
        let bounded_tests = (!train)
            .then(|| affected_cargo_steps(root, paths, &selected))
            .transpose()?;
        let (main, own): (Vec<Package>, Vec<Package>) = selected.into_iter().partition(|p| {
            !p.manifest.starts_with("rust/worker/") && !p.manifest.starts_with("rust/spikes/")
        });
        if main.iter().any(|p| p.lint)
            || bounded_tests
                .as_ref()
                .is_some_and(|steps| !steps.is_empty())
            || full
        {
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
            &if train { names(false, &main) } else { vec![] },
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
                if train {
                    std::slice::from_ref(&package.name)
                } else {
                    &[]
                },
            ));
        }
        steps.extend(bounded_tests.into_iter().flatten());
    }
    if train && enabled("full") {
        steps.push(step(
            "affected-tests",
            &["python3", "tools/affected_tests.py", "--full", "--run"],
        ));
    } else if let Some(mut affected) = affected {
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
    steps.sort_by_key(Step::is_test);
    Ok((selection, steps))
}
