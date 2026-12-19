//! Role header and role skill of a writer prompt; the header words come from the file the
//! Python spawner reads too (src/plangraph/config/role_headers.json).
use pg_worker_core::writer_prompt::{leading_skill, ROLE_HEADERS};
use serde_json::Value;

const MERGE_MODE: &str = "MERGE WRITER";
/// Instructions for writer turns managed by the native driver.
pub const NATIVE_RULES: &str = concat!(
    "Native writer rules: new code is Rust with Rust tests. ",
    "For a Python fix, port the capability and its tests to Rust, switch callers and delete the old implementation and tests. ",
    "New shell or Node source files and additions to tools/new_code_allowlist.txt require an operator D-id.\n",
    "Do not push. Commit your work and end your turn: the driver reviews the finished batch with other-family reviewers, resumes this session for findings, and runs the affected checks after acceptance.\n",
    "Use the inherited shared CARGO_TARGET_DIR for every Cargo command, including reviews and preflight. Never override it with a private /tmp or worktree target, --target-dir, or Cargo configuration.",
);
const PORT_RULE: &str = "port the capability and its tests to Rust";

/// Render the configured header for an agent and role.
pub fn header(agent: &str, role: &str) -> String {
    let table: Value = serde_json::from_str(ROLE_HEADERS).expect("role_headers.json is valid");
    let name = table["agents"][agent]
        .as_str()
        .map_or_else(|| format!("the {agent} agent"), str::to_owned);
    table["roles"][role]
        .as_str()
        .expect("role header exists")
        .replace("{agent}", &name)
}
/// Recognize merge authority only on the opening line of the brief.
pub(crate) fn merge_writer_body(brief: &str) -> Option<&str> {
    let (mode, body) = brief.split_once('\n')?;
    (mode.trim_end_matches('\r') == MERGE_MODE).then(|| body.trim_start_matches(['\r', '\n']))
}

/// Recognize a leading batch skill, merge mode or the sections of a generated batch brief.
pub(crate) fn is_batch(brief: &str) -> bool {
    merge_writer_body(brief).is_some()
        || leading_skill(brief) == Some("batch-writer")
        || (brief.lines().any(|line| line == "# Items") && brief.contains("\n# Run values"))
}

/// Select the writer skill for the supplied brief.
pub fn skill_name(brief: &str) -> &'static str {
    if is_batch(brief) {
        "batch-writer"
    } else {
        "implement"
    }
}
/// Render the role header and place the typed batch items before the writer workflow.
pub fn compose(agent: &str, brief: &str, skill: Option<&str>) -> String {
    let (mode, role, brief) = match merge_writer_body(brief) {
        Some(body) => (format!("{MERGE_MODE}\n\n"), "merge_writer", body),
        None => (String::new(), "implement", brief),
    };
    let head = header(agent, role);
    let body = brief
        .strip_prefix(head.as_str())
        .map_or(brief, |rest| rest.trim_start_matches('\n'));
    let skill_text = skill.unwrap_or_default();
    let rules_block = |body: &str| {
        if agent != "codex" {
            return String::new();
        }
        let rules = if skill_text.contains(PORT_RULE) || body.contains(PORT_RULE) {
            NATIVE_RULES.split_once('\n').unwrap().1
        } else {
            NATIVE_RULES
        };
        format!("{rules}\n\n")
    };
    if body.starts_with(crate::batch_writer_brief::RENDERED_HEADER) {
        if let Some((items, run)) = body.rsplit_once("\n# Run values\n") {
            let workflow = format!("{skill_text}\n{}", rules_block(items));
            let workflow = workflow.trim();
            let full_workflow = format!("{skill_text}\n{NATIVE_RULES}");
            if workflow.is_empty()
                || items.trim_end().ends_with(workflow)
                || (agent == "codex" && items.trim_end().ends_with(full_workflow.trim()))
            {
                return format!("{mode}{head}\n\n{body}");
            }
            return format!(
                "{mode}{head}\n\n{}\n\n{workflow}\n\n# Run values\n{run}",
                items.trim_end()
            );
        }
    }
    let (skill_block, body) = match skill {
        Some(text) => (
            format!("{text}\n"),
            body.strip_prefix(text)
                .map_or(body, |rest| rest.trim_start_matches('\n')),
        ),
        None => (String::new(), body),
    };
    let body = if agent == "codex" {
        body.strip_prefix(NATIVE_RULES)
            .map_or(body, |rest| rest.trim_start_matches('\n'))
    } else {
        body
    };
    let rules_block = rules_block(body);
    let body = body.strip_prefix(&rules_block).unwrap_or(body);
    format!("{mode}{head}\n\n{skill_block}{rules_block}{body}")
}

/// Keep the explicit mode first when a native launch adds its memory preface.
pub fn with_memory(prompt: &str, memory: &str) -> String {
    match merge_writer_body(prompt) {
        Some(body) => format!("{MERGE_MODE}\n\n{memory}{body}"),
        None => format!("{memory}{prompt}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An explicit opening mode scopes merge authority to the assigned heads.
    #[test]
    fn merge_writer_mode_precedes_the_header_and_retains_all_three_heads() {
        let heads = ["1".repeat(40), "2".repeat(40), "3".repeat(40)];
        let brief = format!("MERGE WRITER\n\nAssigned heads:\n{}\n", heads.join("\n"));
        let skill = include_str!("../../../skills/batch-writer/SKILL.md");
        assert_eq!(skill_name(&brief), "batch-writer");
        let rendered = compose("codex", &brief, Some(skill));
        assert!(rendered.starts_with("MERGE WRITER\n\nYou run as the Codex agent."));
        assert!(rendered.contains("Merge only the heads listed in the brief"));
        assert!(!rendered.contains(&header("codex", "implement")));
        assert_eq!(rendered.matches("MERGE WRITER\n\n").count(), 1);
        assert!(rendered.ends_with(&format!("Assigned heads:\n{}\n", heads.join("\n"))));
        assert_eq!(compose("codex", &rendered, Some(skill)), rendered);
        let with_memory = with_memory(&rendered, "Memory preface\n\n");
        assert!(with_memory.starts_with("MERGE WRITER\n\nMemory preface\n\nYou run as"));

        let quoted = format!("# Items\n\n{brief}");
        assert!(compose("codex", &quoted, Some(skill)).starts_with(&header("codex", "implement")));
    }

    #[test]
    fn writer_briefs_carry_the_port_rule_and_respect_commit_authority() {
        let batch = include_str!("../../../skills/batch-writer/SKILL.md");
        let piecewise = include_str!("../../../src/plangraph/review/writer_brief.md");
        let feeder = include_str!("../../../deploy/feeder/house-rules.md");
        let planner =
            include_str!("../../../skills/plangraph-planning/references/task-contract.md");
        for brief in [batch, piecewise, feeder, planner] {
            assert_eq!(brief.matches(PORT_RULE).count(), 1);
            assert_eq!(compose("codex", brief, None).matches(PORT_RULE).count(), 1);
        }
        assert!(batch.contains("`git reset` a commit away"));
        assert_eq!(
            compose("codex", batch, Some(batch))
                .matches(PORT_RULE)
                .count(),
            1
        );
    }

    #[test]
    fn header_names_codex_without_autoos() {
        let text = header("codex", "implement");
        assert!(text.contains("Codex") && !text.contains("AutoOS") && !text.contains("opencode"));
        assert!(header("codex", "review").contains("read-only"));
    }

    #[test]
    fn a_native_writer_can_commit_to_its_detached_worktree() {
        let prompt = compose("codex", "# Batch writer brief", None);
        assert!(prompt.contains("Git commit is allowed and required in the assigned worktree"));
        assert!(!prompt.contains("on your own lane branch"));
        assert!(prompt.contains("Do not push. Commit your work and end your turn"));
    }

    #[test]
    fn the_writer_header_respects_push_authorisation_in_run_values() {
        let prompt = compose("claude", "# Batch writer brief", None);
        assert!(prompt.contains("never push without explicit authorization in the brief"));
        assert!(!prompt.contains("Do not push. Commit your work and end your turn"));
    }
    #[test]
    fn skill_comes_once_after_header() {
        let skill = "---\nname: batch-writer\n---\nbody\n";
        let brief = "x\n# Items\na\n\n# Run values\nNAME: n\n";
        assert_eq!(skill_name(brief), "batch-writer");
        let out = compose("codex", brief, Some(skill));
        assert!(out.starts_with(&header("codex", "implement")));
        assert!(out.contains(&format!("\n\n{skill}\n{NATIVE_RULES}\n\nx\n")));
        assert_eq!(compose("codex", &out, Some(skill)), out);
        let own = format!("{skill}\n{brief}");
        assert_eq!(
            compose("codex", &own, Some(skill)).matches(skill).count(),
            1
        );
    }
    #[test]
    fn prompts_of_two_briefs_share_header_and_skill() {
        let skill = "S\n";
        let a = compose("codex", "A", Some(skill));
        let b = compose("codex", "B", Some(skill));
        let prefix = format!(
            "{}\n\n{skill}\n{NATIVE_RULES}\n\n",
            header("codex", "implement")
        );
        assert!(a.starts_with(&prefix) && b.starts_with(&prefix));
        assert_eq!(skill_name("plain"), "implement");
    }

    #[test]
    fn fleet_batch_prompt_leaves_review_to_the_batch_writer() {
        let skill = "batch writer skill\n";
        let brief = "# Items\n\n# Run values\n";
        assert_eq!(
            compose("claude", brief, Some(skill)),
            format!("{}\n\n{skill}\n{brief}", header("claude", "implement"))
        );
    }
}

#[cfg(test)]
#[test]
fn leading_batch_skill_selects_batch_writer_without_run_sections() {
    let brief = "You run as the Codex agent.\n\n---\nname: batch-writer\ndescription: Batch work\n---\n# Batch writer\n";
    assert_eq!(skill_name(brief), "batch-writer");
    assert_eq!(
        skill_name("Implement this.\n\nA quoted name: batch-writer"),
        "implement"
    );
}
