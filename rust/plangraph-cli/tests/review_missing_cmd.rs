use serde_json::{json, Value};
use std::io::Write;
use std::process::{Command, Stdio};

const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const C: &str = "cccccccccccccccccccccccccccccccccccccccc";
const M: &str = "dddddddddddddddddddddddddddddddddddddddd";

fn delivery(repo: &str, pr: u64, head: &str, key: &str, path: &str) -> Value {
    json!({"repo":repo,"pr":pr,"head":head,"merge_sha":M,"merged_at":"2026-11-26T00:00:00Z",
        "key":key,"paths":[path]})
}

fn seat(repo: &str, head: &str, key: &str) -> Value {
    json!({"repo":repo,"head":head,"key":key})
}

fn project(landings: &[Value], counted: &[Value]) -> Value {
    let mut child = Command::new(env!("CARGO_BIN_EXE_plangraph"))
        .args(["review", "missing", "--input"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let input = json!({"since":"2026-11-25T07:34:00Z","landings":landings,"counted":counted,
        "unavailable":{"unavailable-repo":"landing_index_unavailable"}});
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn review_missing_ranks_paths_and_matches_counted_seats_by_repository_head_and_item() {
    let gate = delivery("sample", 1, A, "sample:ONE", ".github/workflows/tests.yml");
    let mut past = delivery("sample", 7, C, "sample:OLD", "src/auth.rs");
    past["merged_at"] = json!("2026-11-25T06:33:59-01:00");
    let rows = [
        past,
        delivery("sample", 5, C, "sample:FIVE", "src/auth.rs"),
        delivery("sample", 4, C, "sample:FOUR", "src/lib.rs"),
        delivery("sample", 3, B, "sample:THREE", "deploy/runtime.service"),
        gate.clone(),
        gate,
        delivery("sample", 1, A, "sample:TWO", "src/auth.rs"),
        delivery("other", 1, A, "sample:ONE", "config/secrets.json"),
    ];
    let initial = project(&rows, &[]);
    assert_eq!(initial["count"], 5);
    assert_eq!(
        initial["unavailable"]["unavailable-repo"],
        "landing_index_unavailable"
    );
    let heads = initial["heads"].as_array().unwrap();
    assert_eq!(
        heads
            .iter()
            .map(|h| h["pr"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        [1, 3, 5, 1, 4]
    );
    assert_eq!(heads[0]["classes"], json!(["gate", "auth"]));
    assert_eq!(heads[0]["keys"], json!(["sample:ONE", "sample:TWO"]));
    let wrong = [
        seat("sample", B, "sample:ONE"),
        seat("sample", A, "sample:OTHER"),
    ];
    assert_eq!(project(&rows, &wrong), initial);
    let one = [
        seat("sample", A, "sample:ONE"),
        seat("sample", A, "sample:ONE"),
    ];
    let partial = project(&rows, &one);
    assert_eq!(partial["count"], 5);
    assert_eq!(partial["heads"][0]["missing_keys"], json!(["sample:TWO"]));
    let all = [one[0].clone(), seat("sample", A, "sample:TWO")];
    let reviewed = project(&rows, &all);
    assert_eq!(reviewed["count"], 4);
    assert_eq!(reviewed["heads"][2]["repo"], "other");
    assert_eq!(reviewed["heads"][2]["missing_keys"], json!(["sample:ONE"]));
}
