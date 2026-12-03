use super::*;

#[test]
fn preview_and_apply_refuse_unbound_state_with_any_progress() {
    let targets = [target("bin:app", "fixture", &[])];
    let host = host_of(&[]);
    let rows = Rows::default();
    for progress in [
        r#"{"done":["bin:app@fixture"]}"#,
        r#"{"plan":"","failed":"bin:app@fixture"}"#,
        r#"{"cleanup":[["fixture","bin:app"]]}"#,
    ] {
        let mut state: PostState = serde_json::from_str(progress).unwrap();
        let expected = "the state names no plan; fix or clear it";
        let preview = dry_run(&targets, REV, &state);
        let applied = apply(&targets, &gate(), &host, &rows, &mut state, &mut |_| {
            panic!("incompatible state must not be checkpointed")
        });
        assert_eq!(applied.unwrap_err(), expected, "{progress}");
        assert_eq!(preview, Err(expected.into()), "{progress}");
    }
}
