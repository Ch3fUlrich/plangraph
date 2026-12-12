use super::*;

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
                "head_acceptance": {"head": red.parts[1].head},
            }],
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
