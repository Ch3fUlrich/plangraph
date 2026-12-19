//! Draft lanes and description edits have separate conditions and test evidence.

use saphyr::{LoadableYamlNode, Yaml};

const METADATA: &str = "github.event_name == 'pull_request' && github.event.action == 'edited' && !github.event.changes.base && (github.event.changes.body || github.event.changes.title)";
const DRAFT: &str = "github.event_name == 'pull_request' && github.event.pull_request.draft && startsWith(github.head_ref, 'lane/') && !github.event.changes.base";

/// Retrieve a scalar field with a diagnostic for absent wiring.
fn field<'a>(node: &'a Yaml<'_>, key: &str) -> &'a str {
    node[key]
        .as_str()
        .unwrap_or_else(|| panic!("missing {key}"))
}

/// Evaluate the conjunction of its supported terms against each pull-request fixture.
fn shortcuts_draft(expression: &str, draft: bool, changed_base: bool, head: &str) -> bool {
    expression.split(" && ").all(|term| match term {
        "github.event_name == 'pull_request'" => true,
        "!github.event.changes.base" => !changed_base,
        "github.event.pull_request.draft" => draft,
        "startsWith(github.head_ref, 'lane/')" => head.starts_with("lane/"),
        other => panic!("unrecognized draft shortcut term: {other}"),
    })
}

/// Base edits select the real jobs and ordinary draft lanes use the no-test step.
#[test]
fn draft_lane_test_proof_depends_on_base_and_ready_state() {
    let workflows =
        Yaml::load_from_str(include_str!("../../../../.github/workflows/tests.yml")).unwrap();
    let workflow = &workflows[0];
    let jobs = &workflow["jobs"];
    let gate = &jobs["ci-gate"];
    let expr = |body: &str| format!("${{{{ {body} }}}}");
    let suites = expr(&format!("!({DRAFT}) && !({METADATA})"));
    let select_condition = field(&jobs["select"], "if");
    assert_eq!(select_condition, suites);
    let (draft_shortcut, _) = select_condition
        .strip_prefix("${{ !(")
        .unwrap()
        .split_once(") && !(")
        .unwrap();
    for (draft, changed_base, head, shortcut) in [
        (true, true, "lane/example", false),
        (true, false, "lane/example", true),
        (false, false, "lane/example", false),
        (true, false, "batch/example", false),
    ] {
        assert_eq!(
            shortcuts_draft(draft_shortcut, draft, changed_base, head),
            shortcut
        );
    }
    assert_eq!(field(gate, "if"), expr("always()"));
    assert_eq!(
        field(gate, "name"),
        expr(&format!("{METADATA} && 'ci-pr-description' || 'ci-gate'"))
    );
    assert!(field(workflow, "run-name").contains(&format!(
        "({DRAFT}) && format('Draft lane check {{0}}', github.run_id)"
    )));
    assert!(field(workflow, "run-name").contains("format('PR metadata check {0}', github.run_id)"));

    let steps = gate["steps"].as_sequence().unwrap();
    let step = |key: &str, value: &str| {
        steps
            .iter()
            .find(|step| step.as_mapping_get(key).and_then(Yaml::as_str) == Some(value))
            .unwrap()
    };
    assert_eq!(field(step("name", "Gate"), "if"), suites);
    assert_eq!(
        field(step("name", "Gate (jobs added beside the suites)"), "if"),
        suites
    );
    let policy_or_suites = format!("!({DRAFT}) || ({METADATA})");
    assert_eq!(
        field(step("uses", "actions/checkout@v4"), "if"),
        expr(&policy_or_suites)
    );
    assert_eq!(
        field(step("name", "Commit trailers"), "if"),
        expr(&format!("always() && (github.event_name == 'pull_request' || github.event_name == 'push') && ({policy_or_suites})"))
    );
    assert_eq!(
        field(step("name", "Draft lane without test proof"), "if"),
        expr(&format!("({DRAFT}) && !({METADATA})"))
    );
    let triggers = workflow["on"]["pull_request"]["types"]
        .as_sequence()
        .unwrap();
    assert!(triggers
        .iter()
        .any(|action| action.as_str() == Some("synchronize")));
    assert!(!triggers
        .iter()
        .any(|action| action.as_str() == Some("ready_for_review")));
    let group = &workflow["concurrency"];
    assert!(field(group, "cancel-in-progress").contains("github.event.action != 'labeled'"));
    assert!(field(group, "cancel-in-progress").contains(&format!("!({METADATA})")));
    assert!(field(group, "group").contains(&format!("|| ({METADATA})")));
    assert!(field(group, "group").contains("&& github.run_id || 'pr'"));
}
