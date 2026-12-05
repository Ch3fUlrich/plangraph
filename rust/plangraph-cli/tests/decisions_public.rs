//! The in-repo decisions ledger is public: no line of `decisions/` changes under the public
//! scrub (home paths, hosts, addresses, emails, ids, token and credential shapes, unknown
//! long hex, entropy-flagged tokens). The whole-tree `scrub_check` CI job scans it as well.
use std::path::Path;

#[test]
fn decisions_dir_passes_the_public_scrub() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(pg_worker_core::decisions_paths::DIR);
    let hits = plangraph_cli::decisions::check_dir(&dir).unwrap();
    assert!(
        hits.is_empty(),
        "lines the public scrub would change (run `plangraph decisions check`):\n{}",
        hits.join("\n")
    );
}

#[test]
fn decisions_dir_holds_the_whole_ledger() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for file in pg_worker_core::decisions_paths::LEDGER {
        let text =
            std::fs::read_to_string(root.join(file)).unwrap_or_else(|e| panic!("{file}: {e}"));
        assert!(text.contains("D-"), "{file} names no decision");
    }
    let log = std::fs::read_to_string(root.join(pg_worker_core::decisions_paths::LOG)).unwrap();
    assert!(log.lines().filter(|l| l.starts_with("| D-")).count() > 1000);
}
