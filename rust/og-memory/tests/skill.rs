//! The structured-memory skill stays short and describes only the og-memory paths:
//! no per-project graph mandate, no Task writes, no automatic offline-sync claim.
fn skill() -> String {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../skills/structured-memory/SKILL.md"
    );
    std::fs::read_to_string(path).unwrap()
}

#[test]
fn skill_is_at_most_120_lines() {
    let lines = skill().lines().count();
    assert!(lines <= 120, "structured-memory SKILL.md has {lines} lines");
}

#[test]
fn skill_has_no_per_project_graph_mandate_task_write_or_offline_sync_claim() {
    let text = skill().to_lowercase();
    for phrase in [
        "one graph per project",
        "own omnigraph graph",
        "omnigraph_graph_id=",
        "graph matching the repository folder name",
        "`tracks`",
        "insert task",
        "device branch",
        "device/",
        "omnigraph-sync",
        "sync is automatic",
    ] {
        assert!(!text.contains(phrase), "skill must not say: {phrase}");
    }
}

#[test]
fn skill_names_remember_recall_supersede_and_failures() {
    let text = skill();
    for phrase in [
        "og-memory remember",
        "og-memory recall",
        "--history true",
        "## Supersede",
        "## Failures",
        "## What never goes in",
        "the `Task` kind",
        "og-memory sync-disable",
    ] {
        assert!(text.contains(phrase), "skill must say: {phrase}");
    }
}
