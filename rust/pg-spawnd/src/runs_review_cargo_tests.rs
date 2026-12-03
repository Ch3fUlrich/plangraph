use super::*;
use pg_worker_core::run::{group::Confinement, supervise::Config, supervisor::SupervisorCfg};

#[test]
fn native_review_reclaims_its_private_cargo_target_on_success_and_failure() {
    use std::os::unix::fs::MetadataExt;

    let mut retained = Vec::new();
    for (exit, status) in [(0, "completed"), (1, "failed")] {
        let dir = tempfile::tempdir().unwrap();
        let runs = Runs::new(Arc::new(
            Supervisor::new(SupervisorCfg::new(Config {
                state_dir: dir.path().into(),
                confinement: Confinement::Plain,
                ..Config::default()
            }))
            .unwrap(),
        ));
        let unrelated = dir.path().join("shared-target");
        std::fs::create_dir(&unrelated).unwrap();
        std::fs::write(unrelated.join("keep"), "shared").unwrap();
        let mut target = None;
        let args = json!({"prompt":"fixture","card":{},"wait_seconds":10});
        let result = runs
            .spawn_using(
                dir.path(),
                args.as_object().unwrap(),
                "local",
                json!("review"),
                json!({"first_leg":{"harness":"claude","family":"anthropic"}}),
                |state, request| {
                    let scratch = state
                        .join("launch")
                        .join(request["run_id"].as_str().unwrap())
                        .join("plangraph-claude-review-fixture");
                    let cargo = scratch.join("cargo-target");
                    std::fs::create_dir_all(&cargo).unwrap();
                    std::fs::write(scratch.join("keep"), "adapter artifact").unwrap();
                    target = Some(cargo.clone());
                    Ok(crate::launch::LaunchSpec {
                        argv: vec![
                            "/bin/sh".into(),
                            "-c".into(),
                            format!("dd if=/dev/zero of=\"$CARGO_TARGET_DIR/output\" bs=4096 count=4 2>/dev/null && stat -c '%b' \"$CARGO_TARGET_DIR/output\" && exit {exit}"),
                        ],
                        cwd: dir.path().into(),
                        env: [
                            ("CARGO_TARGET_DIR".into(), cargo.display().to_string()),
                            ("CLAUDE_CODE_TMPDIR".into(), scratch.display().to_string()),
                        ].into(),
                        stdin: Some("fixture".into()),
                        prompt: Some("fixture".into()),
                        warnings: None,
                        events: None,
                        max_request_tokens: None,
                        split_inline_diff: false,
                    })
                },
            )
            .unwrap_or_else(|error| panic!("{}", error.into_error_data().message));
        assert_eq!(result["status"], status, "{result}");
        let target = target.unwrap();
        let before = result["stdout_tail"]
            .as_str()
            .unwrap()
            .trim()
            .parse::<u64>()
            .unwrap()
            * 512;
        let after = std::fs::metadata(target.join("output")).map_or(0, |meta| meta.blocks() * 512);
        println!("native review {status}: allocated payload {before}B before exit, {after}B after terminal");
        assert!(before >= 16384);
        assert_eq!(
            std::fs::read_to_string(target.parent().unwrap().join("keep")).unwrap(),
            "adapter artifact"
        );
        assert_eq!(
            std::fs::read_to_string(unrelated.join("keep")).unwrap(),
            "shared"
        );
        if target.exists() {
            retained.push(status);
        }
        assert!(runs
            .supervisor
            .wait_finished(result["run_id"].as_str().unwrap(), Duration::from_secs(5)));
    }
    assert!(
        retained.is_empty(),
        "terminal reviews retained cargo-target: {retained:?}"
    );
}
