use super::*;

/// An unbound native head leaves a legacy part eligible for a free slot.
#[test]
fn parallel_admission_keeps_legacy_heads_when_native_receipts_do_not_bind() {
    let mut fixture = Fixture::new();
    let source = fixture.add("source", &[1, 2], Ci::Running);
    fixture.request.trains.clear();
    let home = fixture.data.path();
    let entries: Vec<_> = source.parts.iter().map(PartIn::from).collect();
    let ready = home.join("ready.json");
    std::fs::write(&ready, serde_json::to_vec(&entries).unwrap()).unwrap();
    fixture.request.admission = Some(Capacity {
        ready,
        free_hosts: 2,
        free_runners: 2,
        publish: false,
    });
    let writer = home.join(".local/state/plangraph/runs/run-writer1");
    std::fs::create_dir_all(&writer).unwrap();
    let record = json!({
        "run_id": "run-writer1", "run_kind": "native-codex", "repo": fixture.fx.path(),
        "admitted_base_sha": fixture.main.tip, "final_head": entries[0].head,
        "reviews": [{"head": entries[0].head, "verdict": "ACCEPT",
            "head_acceptance": {"head": entries[0].head, "seat_runs": [entries[0].receipt.run_id]}}],
        "fast_checks": {"head": entries[0].head, "status": "failed"},
    });
    std::fs::write(writer.join("record.json"), record.to_string()).unwrap();
    fixture.request.batches =
        crate::land::own_replay::native_batches(home, fixture.fx.path()).unwrap();
    let output = fixture.run();
    assert_eq!(output["action"], "test_parallel");
    let candidates = output["candidates"].as_array().unwrap();
    assert_eq!(candidates.len(), 1);
    let manifest: Manifest = cli::read(candidates[0]["manifest"].as_str().unwrap()).unwrap();
    assert_eq!(manifest.parts.len(), 1);
    assert_eq!(manifest.parts[0].pr, 2);
    assert!(manifest.parts[0].receipt.writer_run_id.is_none());
}

/// Parallel admission applies the same writer receipt rule as the periodic train builder.
#[test]
fn parallel_admission_drops_an_unusable_writer_receipt_independently() {
    let mut fixture = Fixture::new();
    let source = fixture.add("source", &[1, 2], Ci::Running);
    fixture.request.trains.clear();
    let home = fixture.data.path();
    let ready = home.join("ready.json");
    let entries: Vec<_> = source.parts.iter().map(PartIn::from).collect();
    std::fs::write(&ready, serde_json::to_vec(&entries).unwrap()).unwrap();
    fixture.request.admission = Some(Capacity {
        ready,
        free_hosts: 2,
        free_runners: 2,
        publish: false,
    });
    for part in &entries {
        let id = format!("run-writer{}", part.pr);
        let writer = home.join(".local/state/plangraph/runs").join(&id);
        std::fs::create_dir_all(&writer).unwrap();
        let status = if part.pr == 1 { "failed" } else { "passed" };
        let record = json!({
            "run_id": id, "run_kind": "native-codex", "repo": fixture.fx.path(),
            "admitted_base_sha": fixture.main.tip, "final_head": part.head,
            "reviews": [{"head": part.head, "verdict": "ACCEPT",
                "head_acceptance": {"head": part.head, "seat_runs": [part.receipt.run_id]}}],
            "fast_checks": {"head": part.head, "status": status},
        });
        std::fs::write(writer.join("record.json"), record.to_string()).unwrap();
    }
    fixture.request.batches =
        crate::land::own_replay::native_batches(home, fixture.fx.path()).unwrap();
    let output = fixture.run();
    assert_eq!(output["action"], "test_parallel");
    let candidates = output["candidates"].as_array().unwrap();
    assert_eq!(candidates.len(), 1);
    let manifest: Manifest = cli::read(candidates[0]["manifest"].as_str().unwrap()).unwrap();
    assert_eq!(manifest.parts.len(), 1);
    assert_eq!(manifest.parts[0].pr, 2);
    assert_eq!(
        manifest.parts[0].receipt.writer_run_id.as_deref(),
        Some("run-writer2")
    );
}

/// Host-scoped replay ranges need a green writer receipt on the accepted review's head.
#[test]
fn native_batches_require_exact_passing_writer_checks() {
    let fixture = Fixture::new();
    let home = fixture.data.path();
    let base = &fixture.main.tip;
    let head = "a".repeat(40);
    let writer = home.join(".local/state/plangraph/hosts/fixture/runs/run-exactwriter");
    std::fs::create_dir_all(&writer).unwrap();
    let mut review = json!({
        "verdict": "ACCEPT", "head": head,
        "head_acceptance": {"head": head, "seat_runs": ["run-review"]},
    });
    let save = |review: &Value, checks: &Value| {
        let record = json!({
            "run_id": "run-exactwriter",
            "run_kind": "native-codex",
            "repo": fixture.fx.path(),
            "admitted_base_sha": base,
            "reviews": [review],
            "fast_checks": checks,
        });
        std::fs::write(writer.join("record.json"), record.to_string()).unwrap();
        crate::land::own_replay::native_batches(home, fixture.fx.path())
            .unwrap()
            .accepted
    };
    assert!(
        save(&review, &Value::Null).is_empty(),
        "missing checks must refuse"
    );
    let stale = json!({"head": "b".repeat(40), "status": "passed"});
    assert!(save(&review, &stale).is_empty(), "stale checks must refuse");
    let mut checks = json!({"head": head, "status": "failed"});
    assert!(save(&review, &checks).is_empty(), "red checks must refuse");
    checks["status"] = json!("passed");
    review["verdict"] = json!("REQUEST_CHANGES");
    assert!(
        save(&review, &checks).is_empty(),
        "rejected review must refuse"
    );
    review["verdict"] = json!("ACCEPT");
    assert_eq!(
        save(&review, &checks)
            .get(&head)
            .expect("discover the exact receipt in the writer host's run directory")
            .writer
            .as_deref(),
        Some("run-exactwriter")
    );
}

/// An empty review route only admits the writer's exact checked head, even without an answers directory.
#[test]
fn check_only_admission_binds_the_writer_the_head_and_the_range() {
    let fixture = Fixture::new();
    let home = fixture.data.path();
    let base = &fixture.main.tip;
    let head = "a".repeat(40);
    let writer = home.join(".local/state/plangraph/hosts/fixture/runs/run-exactwriter");
    std::fs::create_dir_all(&writer).unwrap();
    let mut record = json!({
        "run_id": "run-exactwriter", "run_kind": "native-codex", "repo": fixture.fx.path(),
        "admitted_base_sha": base, "final_head": head,
        "review_status": "deferred_to_batch_seat", "review_causes": [{"reason":"limited"}],
        "writer_checks_only": {"head": head, "accepted_at": 100},
        "fast_checks": {"head": head, "status":"failed"},
    });
    let save = |record: &Value| {
        std::fs::write(writer.join("record.json"), record.to_string()).unwrap();
        crate::land::own_replay::native_batches(home, fixture.fx.path()).unwrap()
    };
    let batches = save(&record);
    let mut part = crate::land::build_tests::part(1, &head, None);
    assert!(batches.is_native(std::iter::once(&part)));
    assert!(!batches.bind_part(&mut part));
    record["fast_checks"]["status"] = json!("passed");
    let batches = save(&record);
    assert!(batches.bind_part(&mut part));
    let gate =
        accept::AcceptGate::new(home.join("absent-answers"), "").with_native_batches(&batches);
    assert_eq!(
        accept::require(&gate, &[part.clone()]).unwrap()[0].rule,
        "writer-checks-only"
    );
    std::fs::create_dir(home.join("absent-answers")).unwrap();
    let error = accept::require(&gate.for_promotion(), std::slice::from_ref(&part)).unwrap_err();
    assert!(
        error.contains("part #1") && error.contains(&head),
        "{error}"
    );
    part.own_base = Some("b".repeat(40));
    assert!(accept::require(&gate, &[part]).is_err());
}

/// A red train leaves its writer and exact failed head parked across driver invocations.
#[test]
fn red_part_stays_parked_after_source_train_leaves_the_request() {
    let mut fixture = Fixture::new();
    let red = fixture.add(
        "red",
        &[1, 2],
        Ci::Red {
            hints: vec![2],
            log: "FAILED tests/test_train.py::test_part - failure".into(),
        },
    );
    let home = fixture.data.path();
    let pace_path = home.join("pace.json");
    let mut pace = Pace::read(&pace_path).unwrap();
    let writer = home.join(".local/state/plangraph/runs/run-originalwriter");
    std::fs::create_dir_all(&writer).unwrap();
    std::fs::write(
        writer.join("record.json"),
        json!({
            "run_id": "run-originalwriter",
            "run_kind": "native-codex",
            "repo": fixture.fx.path(),
            "admitted_base_sha": red.base,
            "reviews": [{
                "verdict": "ACCEPT",
                "head": red.parts[1].head,
                "head_acceptance": {
                    "head": red.parts[1].head,
                    "seat_runs": [red.parts[1].receipt.run_id],
                },
            }],
            "fast_checks": {"head": red.parts[1].head, "status": "passed"},
        })
        .to_string(),
    )
    .unwrap();
    fixture.request.batches =
        crate::land::own_replay::native_batches(home, fixture.fx.path()).unwrap();
    let output = drive_with_pace(
        fixture.fx.path(),
        &fixture.request,
        &fixture.main,
        Some((home, &mut pace)),
    )
    .unwrap();
    let parked = &output["evicted"][0];
    assert_eq!(parked["writer_run"], "run-originalwriter");
    assert_eq!(parked["part_receipt"], json!(red.parts[1].receipt));
    assert_eq!(parked["tests"], json!(["tests/test_train.py::test_part"]));
    assert_eq!(parked["head"], red.parts[1].head);
    assert_eq!(parked["items"], json!(["demo:PART-2"]));
    let replacement: Manifest =
        cli::read(output["candidates"][0]["manifest"].as_str().unwrap()).unwrap();
    fixture.main.tip = replacement.train_sha;
    g(
        fixture.fx.path(),
        &["update-ref", "refs/remotes/origin/main", &fixture.main.tip],
    );
    let ready = home.join("ready.json");
    std::fs::write(
        &ready,
        serde_json::to_vec(&vec![PartIn::from(&red.parts[1])]).unwrap(),
    )
    .unwrap();
    fixture.request.trains.clear();
    fixture.request.admission = Some(Capacity {
        ready,
        free_hosts: 2,
        free_runners: 2,
        publish: false,
    });
    pace.save(&pace_path).unwrap();
    let mut pace = Pace::read(&pace_path).unwrap();
    let next = drive_with_pace(
        fixture.fx.path(),
        &fixture.request,
        &fixture.main,
        Some((home, &mut pace)),
    )
    .unwrap();
    assert_eq!(next["action"], "wait");
}
