use std::fs;
use std::path::Path;
use std::process::{Command, Output};

const GENERAL_MARKER: &str = "<!-- end general skill -->";

/// Exercise the installed command entry point with separate source and project roots.
fn run(action: &str, source: &Path, project: &Path, skill: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_plangraph"))
        .args(["skill", action])
        .arg(source)
        .arg(project)
        .arg(skill)
        .output()
        .unwrap()
}

/// Write a standalone source skill into the caller's temporary checkout.
fn write_source(root: &Path, name: &str, body: &str) -> std::path::PathBuf {
    let directory = root.join("skills").join(name);
    fs::create_dir_all(&directory).unwrap();
    let path = directory.join("SKILL.md");
    fs::write(&path, body).unwrap();
    path
}

#[test]
fn fits_a_skill_and_detects_general_changes_without_overwriting_local_guidance() {
    let source = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let core = "---\nname: research\ndescription: Gather evidence. Use when a decision needs facts.\n---\n\nCite your claims.\n\n## Project fit\nName your evidence sources.\n\n<!-- end general skill -->\n";
    let general = write_source(
        source.path(),
        "research",
        &format!("{core}\nPlangraph-specific rule.\n"),
    );

    let created = run("fit", source.path(), project.path(), "research");
    assert!(
        created.status.success(),
        "{}",
        String::from_utf8_lossy(&created.stderr)
    );
    let fitted = project.path().join(".claude/skills/research/SKILL.md");
    let mut text = fs::read_to_string(&fitted).unwrap();
    assert!(text.contains("skills/research/SKILL.md"));
    assert!(text.contains("General version: sha256:"));
    assert!(!text.contains("Plangraph-specific rule."));
    text.push_str("\nUse the project evidence ledger.\n");
    fs::write(&fitted, &text).unwrap();

    fs::write(&general, format!("{core}\nChanged local rule.\n")).unwrap();
    assert!(run("check", source.path(), project.path(), "research")
        .status
        .success());
    fs::write(
        &general,
        core.replace("Cite your claims.", "Cite every claim."),
    )
    .unwrap();
    let drift = run("check", source.path(), project.path(), "research");
    assert_eq!(drift.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&drift.stdout).contains("DRIFT research"));
    assert_eq!(
        run("fit", source.path(), project.path(), "research")
            .status
            .code(),
        Some(2)
    );
    assert_eq!(fs::read_to_string(fitted).unwrap(), text);
}

#[test]
fn recognizes_general_skill_names_and_refuses_an_unmarked_skill() {
    let source = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    for skill in [
        "coding-principles",
        "plangraph-planning",
        "test-coverage",
        "review",
        "parallel-work",
        "research",
    ] {
        let body = format!(
            "---\nname: {skill}\ndescription: General guidance.\n---\n\n## Project fit\n\nList local rules.\n\n{GENERAL_MARKER}\n"
        );
        write_source(source.path(), skill, &body);
        let output = run("fit", source.path(), project.path(), skill);
        assert!(
            output.status.success(),
            "{skill}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(run("check", source.path(), project.path(), skill)
            .status
            .success());
    }
    write_source(
        source.path(),
        "batch-writer",
        "---\nname: batch-writer\ndescription: Local role.\n---\n\n## Project fit\n",
    );
    let refused = run("fit", source.path(), project.path(), "batch-writer");
    assert_eq!(refused.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&refused.stderr).contains("missing general skill marker"));
    assert_eq!(
        run("fit", source.path(), project.path(), "../research")
            .status
            .code(),
        Some(2)
    );
}

/// Incomplete front matter reaches the command's usual validation diagnostic.
#[test]
fn fit_refuses_missing_front_matter_fields() {
    let source = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    for header in ["description: A skill", "name: research"] {
        write_source(
            source.path(),
            "research",
            &format!("---\n{header}\n---\n\n## Project fit\n\n{GENERAL_MARKER}\n"),
        );
        let output = run("fit", source.path(), project.path(), "research");
        let error = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{error}");
        assert!(
            error.contains("expected matching name, description"),
            "{error}"
        );
        assert!(!project.path().join(".claude").exists());
    }
}

/// Preserve YAML descriptions as one scalar, including folding and embedded punctuation.
#[test]
fn fitted_description_round_trips_multiline_yaml_scalars() {
    for (description, expected) in [
        (
            "description: >-\n  Use this: safe\n  across checkouts.",
            "Use this: safe across checkouts.",
        ),
        (
            "description: \"Use this:\n  across checkouts.\"",
            "Use this: across checkouts.",
        ),
    ] {
        let source = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        write_source(
            source.path(),
            "research",
            &format!(
                "---\nname: research\n{description}\n---\n\n## Project fit\n\n{GENERAL_MARKER}\n"
            ),
        );
        let output = run("fit", source.path(), project.path(), "research");
        assert!(output.status.success(), "{output:?}");
        let fitted =
            fs::read_to_string(project.path().join(".claude/skills/research/SKILL.md")).unwrap();
        let (header, _) = plangraph_cli::evidence::yaml_front_matter(&fitted).unwrap();
        assert_eq!(
            header
                .as_mapping_get("description")
                .and_then(|value| value.as_str()),
            Some(expected)
        );
    }
}
