use super::*;
use pg_worker_core::run::{group::Confinement, supervise::Config, supervisor::SupervisorCfg};

#[test]
fn planner_rejects_outside_outputs_and_exports_declared_artifacts() {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().join("state");
    let cwd = fixture.path().join("checkout");
    std::fs::create_dir(&state).unwrap();
    std::fs::create_dir(&cwd).unwrap();
    let runs = Runs::new(Arc::new(
        Supervisor::new(SupervisorCfg::new(Config {
            state_dir: state.clone(),
            confinement: Confinement::Plain,
            ..Config::default()
        }))
        .unwrap(),
    ));
    let launch = |prompt: String| {
        let args = json!({"prompt":prompt,"card":{},"wait_seconds":5});
        runs.spawn_using(
            &state, args.as_object().unwrap(), "fixture", json!("orchestrate"),
            json!({"first_leg":{"family":"fixture"}}),
            |_, _| Ok(crate::launch::LaunchSpec {
                max_request_tokens: None,
                split_inline_diff: false,
                argv: vec![
                    "sh".into(), "-c".into(),
                    "test -n \"$PLANGRAPH_OUTPUT_DIR\" || exit 17; printf fixture > \"$PLANGRAPH_OUTPUT_DIR/report.txt\"".into(),
                ],
                cwd: cwd.clone(),
                env: BTreeMap::new(),
                stdin: args["prompt"].as_str().map(str::to_owned),
                prompt: args["prompt"].as_str().map(str::to_owned),
                warnings: None,
                events: None,
            }),
        )
    };
    let outside = fixture.path().join("outside");
    let refused = launch(format!("OUTPUT_DIR: `{}`", outside.display())).unwrap_err();
    let refused = refused.into_error_data().message;
    assert!(refused.starts_with("output_outside_run:"), "{refused}");
    assert!(!outside.exists());
    let row = launch("OUTPUT_DIR: planner-output".into())
        .unwrap_or_else(|error| panic!("{}", error.into_error_data().message));
    assert_eq!(row["status"], "completed", "{row}");
    let copied = Path::new(row["output_export"].as_str().unwrap()).join("report.txt");
    assert_eq!(std::fs::read_to_string(copied).unwrap(), "fixture");
    assert_eq!(
        std::fs::read_to_string(cwd.join("planner-output/report.txt")).unwrap(),
        "fixture"
    );
}
