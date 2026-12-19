use std::{collections::BTreeSet, fs, path::Path};

fn read(path: &str) -> String {
    fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(path),
    )
    .unwrap()
}

#[test]
fn quickstart_clears_ready_marker_before_launch() {
    let readme = read("README.md");
    let (preflight, launch) = readme
        .split_once("python -m plangraph.keeper.daemon --config")
        .unwrap();
    assert_eq!(
        preflight.lines().rev().find(|line| !line.is_empty()),
        Some("rm -f .keeper-demo/ready.json")
    );
    assert!(launch.contains("--ready-file .keeper-demo/ready.json"));
}

#[test]
fn docs_map_has_one_inbox_watermark_destination() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let rules = pg_worker_core::writer_docs_map::checkout_rules(&root).unwrap();
    let destinations: Vec<_> = rules
        .iter()
        .filter_map(|(source, docs)| {
            (source == "rust/plangraph-cli/tests/inbox_watermark.rs").then_some(docs.as_slice())
        })
        .collect();
    assert_eq!(destinations, [&["docs/projector.md"]]);
}

/// Each source pattern lists its alternative documents in a single rule.
#[test]
fn docs_map_has_one_rule_per_source_pattern() {
    let map = read(".docs-map");
    let mut sources = BTreeSet::new();
    let mut duplicates = BTreeSet::new();
    for rule in map
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with('#'))
    {
        if let Some((source, _)) = rule.split_once(" -> ") {
            let source = source.trim();
            if !sources.insert(source) {
                duplicates.insert(source);
            }
        }
    }
    assert!(
        duplicates.is_empty(),
        "duplicate docs-map rules: {duplicates:?}"
    );
}

#[test]
fn ready_contract_explains_merged_items() {
    let routes = read("docs/contract/keeper-contract-v1-routes.md");
    let ready = routes
        .split_once("### `GET /v1/ready`")
        .unwrap()
        .1
        .split("\n### ")
        .next()
        .unwrap();
    for field in [
        "`include_merged=1`",
        "`needs_reconcile`",
        "`merged_count`",
        "before applying `n`",
    ] {
        assert!(ready.contains(field), "missing {field}");
    }
}

#[test]
fn ci_docs_distinguish_archive_lints_and_worker_partitions() {
    let guide = read("docs/ci-gate.md");
    for row in [
        "| `rust-lint` |",
        "| `rust-cross` |",
        "partition 1 runs fmt, Clippy and tests",
        "Partition 2 runs tests",
    ] {
        assert!(guide.contains(row), "missing {row}");
    }
}

#[test]
fn spawner_docs_match_admission_and_watchdog_rules() {
    let routing = read("docs/operations/spawner-card-routing.md");
    assert!(routing.contains("D-7209"));
    let disk = read("docs/operations/spawner-disk-admission.md");
    for clause in [
        "replaces the temporary-target fallback",
        "A value of 0 tries once and exits 75",
    ] {
        assert!(disk.contains(clause), "missing {clause}");
    }
    let operations = read("docs/spawner-operations.md");
    let watchdog = operations.split_once("# Watchdog").unwrap().1;
    assert!(!watchdog.contains("process-tree CPU (post-edit only)"));
}

#[test]
fn ci_watch_documents_bootstrap_permissions_and_terminal_parent_refusal() {
    let guide = read("docs/ci-watch.md");
    assert!(guide.contains("create the goal when it is missing"));
    assert!(guide.contains("a terminal parent is refused"));
    assert!(!guide.contains("never changes that parent"));
}
