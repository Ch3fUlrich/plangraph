use super::*;

#[test]
fn a_policy_change_requeues_the_exact_writer_head_once() {
    let state = tempfile::tempdir().unwrap();
    let head = "a".repeat(40);
    let record = json!({
        "run_id":"run-writer", "role":"implement", "run_kind":"native-codex",
        "host":"runner","cwd":state.path(),"session_id":"fixture","final_head":head,
        "ended":10,"status":"completed","resume_number":2
    });
    let owner = Owner::from_record(&record, &head).unwrap();
    let count = std::cell::Cell::new(0);
    let submit = |_: &Path, pinned: &Owner| {
        assert_eq!(pinned.request()["final_head"], head);
        assert_eq!(pinned.request()["resume_number"], 2);
        assert_eq!(pinned.request()["recheck"], true);
        count.set(count.get() + 1);
        Ok(())
    };
    queue_with(state.path(), &owner, "seat pair", 100, submit).unwrap();
    queue_with(state.path(), &owner, "seat pair", 101, submit).unwrap();
    assert_eq!(count.get(), 1);
    queue_with(state.path(), &owner, "changed seat pair", 102, submit).unwrap();
    assert_eq!(count.get(), 2);
    assert!(Owner::from_record(&record, &"b".repeat(40)).is_none());
}
