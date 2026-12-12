//! Pin the workflow fields that consume the full-tier selector.

use saphyr::{LoadableYamlNode, Yaml};
use std::collections::BTreeMap;

/// Associate each selector reference with its job, step, and YAML field.
fn collect_references(node: &Yaml<'_>, path: &str, references: &mut BTreeMap<String, usize>) {
    if let Some(fields) = node.as_mapping() {
        for (key, child) in fields {
            let key = key.as_str().expect("workflow field name");
            collect_references(child, &format!("{path}/{key}"), references);
        }
    } else if let Some(entries) = node.as_sequence() {
        for (index, child) in entries.iter().enumerate() {
            let index = index.to_string();
            let name = child
                .as_mapping_get("name")
                .or_else(|| child.as_mapping_get("uses"))
                .and_then(Yaml::as_str)
                .unwrap_or(&index);
            collect_references(child, &format!("{path}/{name}"), references);
        }
    } else if let Some(text) = node.as_str() {
        let count = text.matches("needs.select.outputs.full").count();
        if count != 0 {
            *references.entry(path.to_owned()).or_default() += count;
        }
    }
}

/// Check the full-tier selector's consumers apart from the separately tested aggregate gate.
pub(super) fn assert_selector_consumers(workflow: &str) {
    let documents = Yaml::load_from_str(workflow).expect("parse tests workflow");
    let jobs = documents[0]
        .as_mapping_get("jobs")
        .and_then(Yaml::as_mapping)
        .expect("workflow jobs");
    let mut actual = BTreeMap::new();
    for (name, job) in jobs {
        let name = name.as_str().expect("workflow job name");
        if name != "ci-gate" {
            collect_references(job, name, &mut actual);
        }
    }
    let expected = BTreeMap::from([
        "helper/if",
        "new-code-lang/steps/actions/cache/restore@v4/if",
        "new-code-lang/steps/Require MIGRATION on a keeper schema rise/if",
        "pytest/strategy/matrix/include",
        "pytest/steps/Check nonempty selection/with/command",
        "pytest/steps/Fleet projection helper/with/shared",
        "pytest/steps/pytest (affected_tests.py run)/with/command",
        "pytest/steps/Upload general Python per-test durations/if",
        "pytest-postgres/strategy/matrix/include",
        "pytest-postgres/steps/Check nonempty collection/with/command",
        "pytest-postgres/steps/Fleet projection helper/with/shared",
        "pytest-postgres/steps/pytest (affected_tests.py run, contract suite + keeper storage tests on Postgres)/with/command",
        "pytest-postgres/steps/Upload Postgres per-test durations/if",
        "rust-test/steps/Report Rust tests nearing their timeout/if",
        "rust-test/steps/Upload Rust timeout advisories/if",
    ].map(|path| (path.to_owned(), 1)));
    assert_eq!(actual, expected, "full-tier selector consumers");
}
