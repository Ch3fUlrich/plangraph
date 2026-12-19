use super::*;

#[test]
fn pending_smart_group_resumes_with_the_settled_pair() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path();
    let pending = state.join("review.pending.json");
    let group = format!("seats-{}", "a".repeat(32));
    let head = "b".repeat(40);
    let primary = "run-smartseat";
    let receipt_dir = state.join("seat-groups");
    fs::create_dir(&receipt_dir).unwrap();
    let receipt = receipt_dir.join(format!("{group}.json"));
    let write = |id: &str, value: &Value| {
        let path = state.join("runs").join(id);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("record.json"), value.to_string()).unwrap();
    };
    write(
        primary,
        &json!({"run_id":primary,"status":"timeout","head_sha":head}),
    );
    save_pending(
        &receipt,
        &json!({"seat_group":group,"runs":[primary],"pending_replacement":true}),
    )
    .unwrap();
    save_pending(
        &pending,
        &json!({
            "head":head,"run_id":primary,"expected_end":9999999999u64,
            "changed_paths":["src/lib.rs"],"writer_families":["openai"],
            "python_src": Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."),
            "group":{"seat_group":group,"seats":[{"run_id":primary}],"pending_replacement":true}
        }),
    )
    .unwrap();
    let running = recover_before(state, &pending, &head, now() + 60.0)
        .unwrap()
        .unwrap();
    assert_eq!(running["status"], "review_running", "{running}");

    let first = "run-deepseek";
    let second = "run-glm";
    for (id, family, model) in [
        (first, "deepseek", "deepseek-v4-flash"),
        (second, "zhipu", "glm-5.3-flash"),
    ] {
        let leg = json!({"id":id,"family":family,"harness":"opencode","tool_mode":"tools"});
        write(
            id,
            &json!({
                "run_id":id,"role":"review","status":"completed","head_sha":head,
                "host":"fixture-worker","chosen_leg":leg,"exit_code":0,
                "served_family":family,"served_model":model,"plan":{"legs":[leg]},
                "stdout_tail":format!("FILES READ: src/lib.rs:1\nHEAD: {head}\nVERDICT: ACCEPT")
            }),
        );
    }
    save_pending(
        &receipt,
        &json!({"seat_group":group,"runs":[first,second],"replaced_run":primary}),
    )
    .unwrap();
    let result = recover_before(state, &pending, &head, now() + 60.0)
        .unwrap()
        .unwrap();
    assert_eq!(result["verdict"], "ACCEPT", "{result}");
    assert_eq!(result["seat_run_ids"], json!([first, second]), "{result}");
    assert_eq!(result["head"], head);
    assert!(!pending.exists());
    assert!(Path::new(result["path"].as_str().unwrap()).is_file());
}
