use super::*;
use serde_json::json;
use std::fs;

#[test]
fn matching_push_destination_does_not_authorize_a_legacy_held_lane() {
    let state = tempfile::tempdir().unwrap();
    let branch = "refs/heads/lane/fixture";
    let prompt = include_str!("../tests/fixtures/feeder-batch-input.txt");
    let members = pg_spawnd::batch_writer_brief::typed_keys(prompt)
        .unwrap()
        .unwrap();
    let run = state.path().join("runs/run-legacy");
    fs::create_dir_all(&run).unwrap();
    let record = run.join("record.json");
    let saved = json!({"status":"unknown", "role":"implement", "item_key":members[0],
        "push_ref":branch})
    .to_string();
    fs::write(&record, &saved).unwrap();

    let cli = ["--state".into(), state.path().to_str().unwrap().into()];
    let card = json!({"push_ref":branch, "lane_override_reason":"previously held branch",
        "lane_admitted":true, "item_keys":[]});
    let admit = |prompt| {
        let request = json!({"prompt":prompt, "card":card}).to_string();
        let mut out = Vec::new();
        execute_with(&cli, request.as_bytes(), &mut out, admit_local_fixture)?;
        Ok::<Value, String>(serde_json::from_slice(&out).unwrap())
    };
    let error = admit(prompt).unwrap_err();
    assert!(error.starts_with(&format!(
        "lane_collision: {} is held by live lane run-legacy",
        members[0]
    )));
    let free = admit("### demo:FREE | fixture\n").unwrap();
    assert!(free["item_keys"]
        .as_array()
        .unwrap()
        .contains(&json!("demo:FREE")));
    let args = json!({"card":{"item_key":"demo:FREE"}});
    assert!(crate::round_progress::admit(state.path(), args.as_object().unwrap()).is_ok());
    assert_eq!(fs::read_to_string(record).unwrap(), saved);
    assert_eq!(fs::read_dir(state.path().join("runs")).unwrap().count(), 1);
}
