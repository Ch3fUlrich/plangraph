use std::fs;
use std::path::PathBuf;

use serde::Deserialize;

#[path = "input_inventory.rs"]
mod inventory;
use inventory::repo_inputs;

use super::{
    inputs::contains as rust_input,
    selection::{select, KEYS},
};

/// Find the checkout used by Cargo or by a remapped nextest archive.
fn root() -> PathBuf {
    std::env::current_dir()
        .unwrap()
        .ancestors()
        .find(|directory| directory.join("rust/Cargo.toml").is_file())
        .expect("CI selector test checkout")
        .canonicalize()
        .unwrap()
}

/// Require every out-of-tree Rust test input to be registered explicitly.
#[test]
fn ci_select_rust_repository_inputs_are_selected() {
    let inputs = repo_inputs(&root());
    for witness in [
        "docs/schemas/examples/hosts.example.json",
        "tests/fixtures/redact_parity.json",
        "tools/check_changelog_docs.py",
        "tools/probe_admission_policy_guard.py",
        "tests/test_fleet_snapshot.py",
        "deploy/watchdog/watchdog.xml",
        "deploy/bootstrap.ps1",
        "deploy/bootstrap.sh",
        "deploy/omniroute/README.md",
        "docs/specs/TRAIN-SELECTION-MODEL.tree.tsv",
        "deploy/omniroute/lib/invoke-go-gate.ps1",
        "deploy/omniroute/clients/models.md",
        "AGENTS.md",
        "skills/fleet-handoff/SKILL.md",
        ".mcp.json",
        "skills/batch-writer/references/procedures.md",
    ] {
        assert!(
            inputs.contains_key(witness),
            "input scan did not find {witness}"
        );
    }
    let missing: Vec<_> = inputs
        .iter()
        .filter(|(path, _)| !rust_input(path))
        .map(|(path, location)| format!("{location}: unlisted Rust input {path}"))
        .collect();
    assert!(missing.is_empty(), "{}", missing.join("\n"));
    assert!(inputs
        .keys()
        .all(|path| select(std::slice::from_ref(path))[2]));
}

/// Compare all paths in the pre-port tree with the Python selector's saved decisions.
#[test]
fn ci_select_selection_golden() {
    #[derive(Deserialize)]
    struct Golden {
        paths: Vec<(String, [bool; 7])>,
    }
    // Snapshot selection for every Git path before the port. Bundle it so shallow CI
    // checkouts and archived test binaries do not need the historical commit.
    let archive = include_bytes!("selection-golden.zip");
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(archive)).unwrap();
    let fixture: Golden =
        serde_json::from_reader(archive.by_name("selection.json").unwrap()).unwrap();
    assert_eq!(fixture.paths.len(), 5671);
    for (path, mut expected) in fixture.paths {
        if matches!(
            path.as_str(),
            "deploy/omniroute/clients/models.md"
                | "deploy/bootstrap.ps1"
                | "deploy/bootstrap.sh"
                | "AGENTS.md"
                | "skills/fleet-handoff/SKILL.md"
                | "skills/batch-writer/references/procedures.md"
                | "skills/plangraph-planning/references/task-contract.md"
                | "src/plangraph/review/writer_brief.md"
                | "tools/affected_tests.py"
                | "tools/merge_batch_plan.py"
                | ".github/actions/fleet-helper/action.yml"
                | "README.md"
                | "catalog/ai-registry.json"
                | "catalog/ai-registry.schema.json"
                | "changelog.d/MCP-SPAWNER-PROJECT-SERVER.md"
                | "deploy/omniroute/clients/litellm/config.yaml"
                | "deploy/omniroute/combos.json"
                | "deploy/watchdog/watchdog.xml"
                | "deploy/omniroute/README.md" // The central gateway cutover test reads this guide.
                | "docs/specs/TRAIN-SELECTION-MODEL.tree.tsv"
                | "docs/ci-gate.md"
                | "docs/contract/keeper-contract-v1-routes.md"
                | "docs/native-codex-writer.md"
                | "docs/operations/spawner-card-routing.md"
                | "docs/operations/spawner-disk-admission.md"
                | "docs/spawner-operations.md"
                | "src/plangraph/config/improve_protected_paths.json"
                | "src/plangraph/fleet_sync/__main__.py"
                | "src/plangraph/fleet_sync/genconfig.py"
                | "tests/_split_ci_environment.py"
                | "tests/merge_batch_env.py"
                | "tests/test_spawner_overflow.py"
                | "tests/test_fleet_snapshot.py"
                | "tools/sync-openhands-profiles.py"
        ) {
            expected[2] = true; // Checkout-relative test inputs gain Rust coverage.
        }
        assert_eq!(select(std::slice::from_ref(&path)), expected, "{path}");
    }
}

/// Verify the scanner recognizes file reads, includes, and selected test names.
#[test]
fn ci_select_scans_unlisted_inputs() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let source = root.join("rust/sample/src/lib.rs");
    fs::create_dir_all(source.parent().unwrap()).unwrap();
    fs::write(
        root.join("rust/sample/Cargo.toml"),
        "[package]\nname = 'sample'\n",
    )
    .unwrap();
    let expressions = [
        r#"include_str!("../../../docs/unlisted.json")"#,
        r##"include_bytes!(r#"../../../docs/unlisted.json"#)"##,
        r#"include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/unlisted.json"))"#,
        r#"std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/unlisted.json"))"#,
        r#"std::fs::read("../../docs/unlisted.json")"#,
        r#"std::fs::read(format!("{}/../../docs/unlisted.json", env!("CARGO_MANIFEST_DIR")))"#,
        r#"{ let _ = '"'; let _ = b'"'; read("docs/unlisted.json") }"#,
        r#"{ let _ = b'"'; include_str!("../../../docs/unlisted.json") }"#,
        r#"include_str!(concat!(env! ( "CARGO_MANIFEST_DIR" ), "/../../docs/unlisted.json"))"#,
        r#"std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().join("docs/unlisted.json"))"#,
    ];
    for path in ["docs/unlisted.json", "setup/unlisted.json"] {
        let asset = root.join(path);
        fs::create_dir_all(asset.parent().unwrap()).unwrap();
        fs::write(&asset, "{}").unwrap();
        for expression in expressions {
            let expression = expression.replace("docs/unlisted.json", path);
            fs::write(
                &source,
                format!("#[test]\nfn input() {{ let _ = {expression}; }}\n"),
            )
            .unwrap();
            let inputs = repo_inputs(&root);
            assert!(
                inputs
                    .get(path)
                    .is_some_and(|location| location.ends_with("lib.rs:2")),
                "{expression}"
            );
            assert!(!rust_input(path), "{expression}");
        }
    }
    let selector = "tests/test_unlisted.py";
    fs::create_dir(root.join("tests")).unwrap();
    fs::write(root.join(selector), "").unwrap();
    let rust = format!("fn selected(test: &str) -> bool {{ test == {selector:?} }}");
    fs::write(&source, rust).unwrap();
    assert!(repo_inputs(&root).contains_key(selector));
    assert!(!rust_input(selector));
    fs::create_dir(root.join(".git")).unwrap();
    fs::write(root.join(".git/config"), "").unwrap();
    fs::write(
        &source,
        format!(
            r##"
fn fixture() {{
    let _ = env!("CARGO_MANIFEST_DIR");
    let _ = Path::new(root).join(".git/config");
    let _ = r#"a multiline snippet
{}../docs/unlisted.json"#;
}}
"##,
            "fixture text\n".repeat(400)
        ),
    )
    .unwrap();
    assert!(repo_inputs(&root).is_empty());
}

/// Require explicit registration for deployment unit templates and Rust test assets.
#[test]
fn ci_select_registered_input_cases() {
    for suffix in crate::deploy_manifest::scan::UNIT_EXTENSIONS {
        for tail in ["", ".in"] {
            for prefix in [
                "deploy/x",
                "deploy/systemd/x",
                "deploy/a/b/x",
                "deploy/systemd/CHANGELOG",
            ] {
                let path = format!("{prefix}{suffix}{tail}");
                assert!(rust_input(&path), "{path}");
                assert!(select(&[path])[2]);
            }
        }
    }

    for (path, expected) in [
        ("docs/guide.md", &[][..]),
        ("docs/schemas-other/input.json", &[][..]),
        ("docs/schemas/hosts.schema.json", &["rust"][..]),
        ("docs/schemas/new/nested/input.json", &["rust"][..]),
        ("./docs/schemas/workspace.schema.json", &["rust"][..]),
        (r"docs\schemas\examples\hosts.example.json", &["rust"][..]),
        ("docs/placement-rules.md", &["rust"][..]),
        ("docs/rust-hooks.md", &["rust"][..]),
        (".docs-map", &["rust"][..]),
        ("docs-map.d/policy", &["rust"][..]),
        ("docs-map.d/sample.map", &["rust"][..]),
        (
            "tests/fixtures/redact_parity.json",
            &["pytest", "pytest-postgres", "rust"][..],
        ),
        (
            "tests/hooks/parity_payloads.json",
            &["pytest", "pytest-postgres", "rust"][..],
        ),
        (
            "src/plangraph/web/agents_schema.json",
            &["pytest", "pytest-postgres", "rust", "browser"][..],
        ),
        (
            "tools/check_changelog_docs.py",
            &["pytest", "pytest-postgres", "rust"][..],
        ),
        (
            "tools/new_code_allowlist.txt",
            &["pytest", "pytest-postgres", "rust"][..],
        ),
        (
            "tools/probe_admission_policy_guard.py",
            &["pytest", "pytest-postgres", "rust", "rust-worker"][..],
        ),
        (
            "src/plangraph/config/secret_paths.json",
            &["pytest", "pytest-postgres", "rust", "rust-worker"][..],
        ),
        (
            "tests/fixtures/unrelated.json",
            &["pytest", "pytest-postgres"][..],
        ),
        ("setup/placement-rules.schema.toml", &KEYS[..]),
        ("deploy/systemd/plangraph-agents-view.service", &KEYS[..]),
        ("rust-toolchain.toml", &KEYS[..]),
    ] {
        let selected: Vec<_> = KEYS
            .into_iter()
            .zip(select(&[path.into()]))
            .filter_map(|(job, enabled)| enabled.then_some(job))
            .collect();
        assert_eq!(selected, expected, "{path}");
    }

    let checkout = root();
    let docs_policy = if checkout.join("docs-map.d").is_dir() {
        "docs-map.d/policy"
    } else {
        ".docs-map"
    };
    for path in [
        docs_policy,
        "docs/rust-hooks.md",
        "tests/hooks/parity_payloads.json",
        "tests/_split_ci_environment.py",
        "tests/merge_batch_env.py",
        "tests/test_spawner_overflow.py",
        "tools/new_code_allowlist.txt",
        "rust-toolchain.toml",
        "deploy/manifest.toml",
        "deploy/systemd/disk-hygiene.env.example",
        "deploy/systemd/keeper-backup.env.example",
        "deploy/systemd/pg-disk-hygiene.service",
        "deploy/systemd/pg-keeper-backup.service",
        "deploy/systemd/pg-keeper-backup.timer",
        "deploy/systemd/pg-throughput.service",
        "deploy/systemd/pg-worktree-sweep.service",
        "deploy/systemd/plangraph-state-shadow@.service",
        "tools/merge_batch_build.py",
        "tools/pgtest.py",
        "tests/fixtures/operator_turns/valid/router/operator-turns.tsv",
        "tests/fixtures/operator_turns/relay-scope-mismatch/router/operator-turns.tsv",
    ] {
        assert!(checkout.join(path).is_file(), "missing {path}");
        assert!(rust_input(path), "{path}");
        assert!(select(&[path.into()])[2]);
    }
    assert!(rust_input("deploy/omniroute/clients/example.jsonc"));
    assert!(select(&["deploy/omniroute/clients/example.jsonc".into()])[2]);

    let payloads = checkout.join("tests/fixtures/operator_turns/valid/router/operator-turns");
    let mut found_payload = false;
    for entry in fs::read_dir(payloads).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|ext| ext == "txt") {
            found_payload = true;
            let relative = path.strip_prefix(&checkout).unwrap().to_string_lossy();
            let relative = relative.replace('\\', "/");
            assert!(rust_input(&relative), "{relative}");
            assert!(select(&[relative])[2]);
        }
    }
    assert!(found_payload, "missing operator-turn text fixture");
}
