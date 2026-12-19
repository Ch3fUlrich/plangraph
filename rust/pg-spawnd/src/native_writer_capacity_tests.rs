/// Three writers share one build slot and one review seat beyond the old retry budgets.
#[test]
fn capacity_queue_preserves_all_three_writer_heads() {
    use std::sync::{atomic::AtomicUsize, Arc, Barrier};
    let build = Arc::new(AtomicUsize::new(0));
    let review = Arc::new(AtomicUsize::new(0));
    let start = Arc::new(Barrier::new(3));
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..3)
            .map(|id| {
                let mut driver = fake(vec![BUSY, SLOT, BUSY, SLOT, BUSY, SLOT]);
                driver.shared_build = Some((Arc::clone(&build), id));
                driver.shared_review = Some((Arc::clone(&review), id));
                driver.review_busy = 4;
                let start = Arc::clone(&start);
                scope.spawn(move || {
                    start.wait();
                    let record = run(
                        &mut driver,
                        json!({"run_id": format!("run-{id}"),
                    "run_kind":"native-codex", "role":"implement"}),
                        "brief",
                    );
                    assert_eq!(record["status"], "completed", "{record}");
                    assert_eq!(driver.turns, 1);
                    assert_eq!(driver.stamped, ["head-1"]);
                    assert!(driver
                        .parked
                        .iter()
                        .any(|row| row["capacity_wait"]["phase"] == "review"));
                    assert!(driver
                        .parked
                        .iter()
                        .any(|row| row["capacity_wait"]["phase"] == "fast-checks"));
                    assert!(driver
                        .parked
                        .iter()
                        .all(|row| !crate::native_writer_policy::live_writer(row)));
                    assert!(driver.parked.iter().all(|row| row["status"] == "running"));
                    assert!(record["capacity_wait"].is_null());
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
    });
}
