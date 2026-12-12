use super::*;
use serde_json::{json, Value};
use std::collections::BTreeMap;

fn example() -> Value {
    let skill = include_str!("../../../skills/batch-writer/SKILL.md");
    let (_, block) = skill
        .split_once("```json\n")
        .expect("documented slices JSON");
    serde_json::from_str(block.split_once("\n```").unwrap().0).unwrap()
}

#[derive(Default)]
struct FakeKeeper {
    rows: BTreeMap<String, Value>,
    writes: usize,
    write_failure: Option<(&'static str, bool)>,
    edit_failure: Option<&'static str>,
}

impl SliceKeeper for FakeKeeper {
    fn show(&mut self, key: &str) -> Result<Option<Value>, String> {
        Ok(self.rows.get(key).cloned())
    }

    fn edit_definition(&mut self, key: &str, mut fields: Value) -> Result<(), String> {
        let row = self.rows.get_mut(key).unwrap();
        if fields.get("priority").is_some() {
            return Err("priority is router-only".into());
        }
        let revised_criteria = fields
            .get("done_criteria")
            .is_some_and(|value| value != &row["done_criteria"]);
        let body = fields.as_object_mut().unwrap();
        for field in ["criteria_reason", "criteria_evidence"] {
            let audit = body.remove(field);
            if revised_criteria
                && !audit
                    .as_ref()
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty() && s.len() <= 600)
            {
                return Err(format!("{field} is required when done_criteria changes"));
            }
        }
        if self.edit_failure == Some(key) {
            return Err("keeper refused edit".into());
        }
        row.as_object_mut().unwrap().append(body);
        Ok(())
    }

    fn create_items(&mut self, items: Vec<Value>) -> Result<(), String> {
        self.writes += 1;
        let failure = self.write_failure.take();
        if let Some((message, false)) = failure {
            return Err(message.into());
        }
        for item in items {
            let key = format!(
                "{}:{}",
                item["project"].as_str().unwrap(),
                item["id"].as_str().unwrap()
            );
            assert!(self.rows.insert(key, item).is_none());
        }
        failure.map_or(Ok(()), |(message, _)| Err(message.into()))
    }
}

#[test]
fn documented_slices_define_exactly_once() {
    let mut payload = example();
    let mut second = payload["items"][0].clone();
    second["id"] = json!("SECOND-SLICE");
    payload["items"].as_array_mut().unwrap().push(second);
    let mut keeper = FakeKeeper::default();
    let first = define(&validate(&payload).unwrap(), &mut keeper, None).unwrap();
    assert_eq!(first.created.len(), 2);
    assert!(first.existing.is_empty());
    let second = define(&validate(&payload).unwrap(), &mut keeper, None).unwrap();
    assert_eq!(second.existing, first.created);
    assert!(second.created.is_empty());
    assert_eq!(keeper.writes, 1);
}

#[test]
fn a_writer_may_revise_its_own_slices_and_skips_other_runs_conflicts() {
    let mut payload = example();
    let mut other = payload["items"][0].clone();
    other["id"] = json!("OTHER-SLICE");
    payload["items"].as_array_mut().unwrap().push(other);
    let mut keeper = FakeKeeper::default();
    define(&validate(&payload).unwrap(), &mut keeper, None).unwrap();
    payload["items"][0]["title"] = json!("Revised owned slice");
    payload["items"][0]["done_criteria"] = json!("The revised fixture passes.");
    payload["items"][0]["priority"] = json!(10);
    payload["items"][1]["title"] = json!("Foreign key collision");
    let owned = BTreeSet::from(["plangraph:EXAMPLE-SLICE".to_owned()]);
    let report = define(&validate(&payload).unwrap(), &mut keeper, Some(&owned)).unwrap();
    assert_eq!(report.edited, ["plangraph:EXAMPLE-SLICE"]);
    assert_eq!(report.skipped, ["plangraph:OTHER-SLICE"]);
    assert_eq!(
        keeper.rows["plangraph:EXAMPLE-SLICE"]["title"],
        "Revised owned slice"
    );
    assert_ne!(
        keeper.rows["plangraph:OTHER-SLICE"]["title"],
        "Foreign key collision"
    );
    assert_eq!(keeper.writes, 1);
    assert_eq!(
        keeper.rows["plangraph:EXAMPLE-SLICE"]["done_criteria"],
        "The revised fixture passes."
    );
    assert_eq!(keeper.rows["plangraph:EXAMPLE-SLICE"]["priority"], 5);
}

#[test]
fn a_refused_edit_does_not_block_a_new_slice() {
    let mut payload = example();
    let mut keeper = FakeKeeper::default();
    define(&validate(&payload).unwrap(), &mut keeper, None).unwrap();
    let mut next = payload["items"][0].clone();
    next["id"] = json!("NEW-SLICE");
    payload["items"][0]["title"] = json!("Revised slice");
    payload["items"].as_array_mut().unwrap().push(next);
    keeper.edit_failure = Some("plangraph:EXAMPLE-SLICE");
    let owned = BTreeSet::from(["plangraph:EXAMPLE-SLICE".to_owned()]);
    let report = define(&validate(&payload).unwrap(), &mut keeper, Some(&owned)).unwrap();
    assert_eq!(report.created, ["plangraph:NEW-SLICE"]);
    assert_eq!(report.skipped, ["plangraph:EXAMPLE-SLICE"]);
    assert!(keeper.rows.contains_key("plangraph:NEW-SLICE"));
}

#[test]
fn titles_only_are_refused_before_any_keeper_write() {
    let mut payload = example();
    payload["items"]
        .as_array_mut()
        .unwrap()
        .push(json!({"title":"Missing detail"}));
    let error = validate(&payload).unwrap_err();
    assert!(error.contains("Missing detail"));
    for field in [
        "project",
        "id",
        "kind",
        "under",
        "slice_parent",
        "priority",
        "Why:",
        "How:",
        "done_criteria",
    ] {
        assert!(error.contains(field), "{error}");
    }
}

#[test]
fn malformed_dependency_keys_and_out_of_range_priority_are_refused() {
    let mut payload = example();
    payload["items"][0]["under"] = json!("plangraph:");
    payload["items"][0]["slice_parent"] = json!("plangraph:ORIGINAL ");
    payload["items"][0]["priority"] = json!(11);
    let error = validate(&payload).unwrap_err();
    for field in ["under", "slice_parent", "priority"] {
        assert!(error.contains(field), "{error}");
    }
}

#[test]
fn done_when_prose_does_not_substitute_for_done_criteria_or_why() {
    let mut payload = example();
    let item = payload["items"][0].as_object_mut().unwrap();
    item.remove("done_criteria");
    item.insert(
        "description".into(),
        json!("Why: \nHow: Use the fixture.\nDone when: The fixture passes."),
    );
    let error = validate(&payload).unwrap_err();
    assert!(error.contains("description Why:"), "{error}");
    assert!(error.contains("done_criteria"), "{error}");
}

#[test]
fn handoff_requires_done_for_the_current_head() {
    let head = "a".repeat(40);
    let done = format!("DONE plangraph:EXAMPLE {head}\nbatch DONE\nHEAD: {head}\n");
    assert!(done_for_head(&done, &head));
    assert!(!done_for_head(&done, &"b".repeat(40)));
    assert!(!done_for_head(&format!("{done}HEAD: {head}\n"), &head));
    assert!(!done_for_head(&format!("BLOCKED fixture\n{done}"), &head));
    assert!(!done_for_head(
        &format!("DONE plangraph:EXAMPLE {head}\nHEAD: {head}\n"),
        &head
    ));
}

#[test]
fn keeper_fields_outside_the_slice_schema_are_refused() {
    let mut payload = example();
    payload["items"][0]["depends_on"] = json!(["OTHER"]);
    assert!(validate(&payload).unwrap_err().contains("depends_on"));
}

#[test]
fn a_lost_create_reply_is_reconciled_without_another_write() {
    let items = validate(&example()).unwrap();
    let mut keeper = FakeKeeper {
        write_failure: Some(("keeper reply lost", true)),
        ..FakeKeeper::default()
    };
    let report = define(&items, &mut keeper, None).unwrap();
    assert!(report.created.is_empty());
    assert_eq!(report.existing, ["plangraph:EXAMPLE-SLICE"]);
    assert_eq!(
        json!(report)["reconciled"],
        json!(["plangraph:EXAMPLE-SLICE"])
    );
    assert_eq!(keeper.writes, 1);
}

#[test]
fn a_refused_create_stays_a_failure_if_the_slice_is_absent() {
    let items = validate(&example()).unwrap();
    let mut keeper = FakeKeeper {
        write_failure: Some(("keeper refused parent", false)),
        ..FakeKeeper::default()
    };
    let error = define(&items, &mut keeper, None).unwrap_err();
    assert!(
        error.contains("plangraph:EXAMPLE-SLICE: keeper refused parent"),
        "{error}"
    );
    assert!(keeper.rows.is_empty());
    assert_eq!(keeper.writes, 1);
}
