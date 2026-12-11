//! The handoff form has one source, `plangraph_cli::handoff_form::HEADINGS`; the skill text and
//! the instruction index must agree with it and with the skills directory.
use plangraph_cli::handoff_form::{check_text, HEADINGS};
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(relative: &str) -> String {
    std::fs::read_to_string(root().join(relative)).unwrap_or_else(|e| panic!("{relative}: {e}"))
}

/// The first fenced block of the skill whose first line is the handoff title.
fn handoff_block(skill: &str) -> Vec<&str> {
    let mut lines = skill.lines();
    while let Some(line) = lines.next() {
        if line.trim_start().starts_with("```") {
            let block: Vec<&str> = lines
                .by_ref()
                .take_while(|l| !l.trim_start().starts_with("```"))
                .collect();
            if block.first().is_some_and(|l| l.starts_with("# Handoff ·")) {
                return block;
            }
        }
    }
    panic!("no handoff form block in the skill");
}

#[test]
fn the_skill_form_carries_the_constant_headings_in_order() {
    let skill = read("skills/fleet-handoff/SKILL.md");
    let block = handoff_block(&skill);
    let headings: Vec<&str> = block.iter().filter_map(|l| l.strip_prefix("## ")).collect();
    assert_eq!(headings, HEADINGS);
}

#[test]
fn the_skill_form_passes_its_own_check_once_filled() {
    let skill = read("skills/fleet-handoff/SKILL.md");
    let mut text = String::from("# Handoff · attended · attended-0001 · 2026-12-11T00:00Z\n");
    for line in handoff_block(&skill).iter().skip(1) {
        text.push_str(line);
        text.push('\n');
        if line.starts_with("## ") {
            text.push_str("- none\n");
        }
    }
    assert_eq!(check_text(&text), Vec::<String>::new());
}

#[test]
fn agents_names_every_skill_directory_and_the_integration_branches() {
    let agents = read("AGENTS.md");
    let mut missing = Vec::new();
    for entry in std::fs::read_dir(root().join("skills")).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !agents.contains(&format!("skills/{name}/")) {
                missing.push(name);
            }
        }
    }
    assert!(
        missing.is_empty(),
        "AGENTS.md does not name skills/<name>/ for: {missing:?}"
    );
    for branch in ["alpha", "beta"] {
        assert!(agents.contains(branch), "AGENTS.md does not name {branch}");
    }
}
