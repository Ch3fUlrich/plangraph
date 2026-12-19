use super::go_statement::*;

const HEAD: &str = "a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1";

/// Require the GO token to start the decision cell or its one numbered ruling.
#[test]
fn go_statement_uses_the_keeper_prefix_grammar() {
    for cell in ["GO #12", "(18:30Z) GO #12", "(~18:3xZ, date -u) GO #12"] {
        assert_eq!(statement(cell), Some("GO #12"), "{cell}");
    }
    for cell in [
        " GO #12",
        "(25:00Z) GO #12",
        "(18:30Z)GO #12",
        "(18:3xZ, date -u 18:30Z) GO #12",
        "RULINGS. (1) GO #12; (2) GO #13",
    ] {
        assert_eq!(statement(cell), None, "{cell}");
    }
    assert_eq!(statement("RULINGS. (1) (2) GO #12"), Some("GO #12"));
}

/// Keep the dated prefix in a single implementation across the tracked source tree.
#[test]
fn test_no_second_go_prefix_pattern_in_this_repository() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let tracked = std::process::Command::new("git")
        .args(["ls-files", "-z", "--", "src", "tools", "rust", "skills"])
        .current_dir(&root)
        .output()
        .unwrap();
    assert!(tracked.status.success(), "{tracked:?}");
    let tracked = String::from_utf8(tracked.stdout).unwrap();
    let mut hits = Vec::new();
    for name in tracked.split_terminator('\0') {
        let path = root.join(name);
        if !matches!(
            path.extension().and_then(|extension| extension.to_str()),
            None | Some("py" | "rs" | "sh" | "mjs" | "js")
        ) || !path.is_file()
        {
            continue;
        }
        let bytes = std::fs::read(path).unwrap();
        for (line_number, line) in String::from_utf8_lossy(&bytes).lines().enumerate() {
            if [concat!("[0-9x]", "Z"), concat!(", date -u", ")?")]
                .iter()
                .any(|pattern| line.contains(pattern))
            {
                hits.push((name, line_number + 1));
            }
        }
    }
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0].0, "rust/plangraph-cli/src/land/go_statement.rs");
}

#[test]
fn the_field_grammar_is_the_plain_decimal_the_python_gate_requires() {
    assert_eq!(migration_field("GO #9; MIGRATION 3; PLAN x"), Ok(Some(3)));
    assert_eq!(migration_field("GO #9"), Ok(None));
    assert_eq!(migration_field("MIGRATION 3 GO #9"), Ok(None));
    assert_eq!(
        migration_field("GO #9; MIGRATION-NOTE staged; MIGRATION 3"),
        Ok(Some(3))
    );
    assert_eq!(migration_field("GO #9; MIGRATION-NOTE staged"), Ok(None));
    assert_eq!(migration_field("GO #9; MIGRATION"), Ok(None));
    for bad in [
        "GO #9; MIGRATION +3",
        "GO #9; MIGRATION 03",
        "GO #9; MIGRATION  3",
        "GO #9; MIGRATION 0",
        "GO #9; MIGRATION three",
        "GO #9; MIGRATION 3; MIGRATION 3",
    ] {
        assert!(migration_field(bad).is_err(), "{bad}");
    }
}

#[test]
fn a_row_for_another_pull_request_or_head_supplies_no_evidence() {
    let aliases = Default::default();
    let row = format!("GO owner/name PR #9 GO-HEAD {HEAD}; MIGRATION 3");
    assert_eq!(
        migration_for(&row, "owner/name", 9, HEAD, &aliases),
        Ok(Some(3))
    );
    assert_eq!(
        migration_for(
            &format!("GO #9 GO-HEAD {HEAD}"),
            "owner/name",
            9,
            HEAD,
            &aliases
        ),
        Ok(None)
    );
    let other = "b".repeat(40);
    assert!(migration_for(&row, "owner/name", 9, &other, &aliases).is_err());
    assert!(migration_for(&row, "owner/name", 10, HEAD, &aliases).is_err());
    assert!(migration_for("GO #9; MIGRATION 3", "owner/name", 9, HEAD, &aliases).is_err());
    let two = format!("GO #9 GO-HEAD {HEAD} GO-HEAD {HEAD}; MIGRATION 3");
    assert!(migration_for(&two, "owner/name", 9, HEAD, &aliases).is_err());
    assert!(migration_for(
        &row.replace("GO owner", "GO other"),
        "owner/name",
        9,
        HEAD,
        &aliases
    )
    .is_err());
}

/// A recorded migration GO remains bound to the same project and PR after a rewrite.
#[cfg(unix)]
#[test]
fn migration_resolves_a_historical_go_head() {
    let old = "b".repeat(40);
    let new = HEAD.to_owned();
    let aliases = crate::keeper_commit_map::Aliases::from_pairs([(&old, &new)]).unwrap();
    let row = format!("GO owner/name PR #9 GO-HEAD {old}; MIGRATION 3");
    assert_eq!(
        migration_for(&row, "owner/name", 9, HEAD, &aliases),
        Ok(Some(3))
    );
    assert!(migration_for(&row, "owner/name", 10, HEAD, &aliases).is_err());
    assert!(migration_for(&row, "other/name", 9, HEAD, &aliases).is_err());
}
