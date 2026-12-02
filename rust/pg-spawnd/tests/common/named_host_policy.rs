use serde_json::{json, Value};

pub fn host_policy_cases() -> [(Value, bool); 9] {
    let policy =
        |exceptions| json!({"hosts":[{"name":"fixture-host"}], "host_exceptions":exceptions});
    let row = |host, decision, until| json!({"host":host,"decision":decision,"until":until});
    let today = chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now())
        .date_naive()
        .to_string();
    [
        (
            policy(json!([row("fixture-host", "D-1", today.as_str())])),
            true,
        ),
        (json!({"hosts":[]}), true),
        (policy(json!([])), false),
        (
            policy(json!([row("fixture-host", "D-1", "2000-01-01")])),
            false,
        ),
        (
            policy(json!([row("other-host", "D-1", "2999-01-01")])),
            false,
        ),
        (
            policy(json!([row("fixture-host", "D-no", "2999-01-01")])),
            false,
        ),
        (
            policy(json!([row("fixture-host", "D-1", "2999-02-29")])),
            false,
        ),
        (
            policy(json!([row("fixture-host", "D-1", "2999-01-01")])),
            true,
        ),
        (
            policy(json!([
                row("fixture-host", "D-1", "2999-01-01"),
                row("other-host", "D-2", "2000-01-01")
            ])),
            true,
        ),
    ]
}
