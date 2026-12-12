use super::*;

/// Byte-heavy patches must split even when they fit the changed-line budget.
#[test]
fn large_review_splits_a_580_kb_hunk_at_the_leg_byte_limit() {
    let lines: Vec<_> = (0..290)
        .map(|line| format!("+{line:03}{}\n", "x".repeat(1995)))
        .collect();
    let bytes = format!(
        "diff --git a/src/lib.rs b/src/lib.rs\n@@ -0,0 +1,290 @@\n{}",
        lines.concat()
    )
    .into_bytes();
    assert!(bytes.len() >= 580_000);
    let files = [MeasuredPatch {
        paths: vec!["src/lib.rs".into()],
        bytes,
        item: None,
        generated: false,
    }];
    let leg = json!({"id":"fixture", "tool_mode":"tools"});
    let cap = 80_000;
    let limits =
        ReviewLimits::from_policy(&json!({"legs":{"fixture":{"max_patch_bytes":cap}}}), &leg);
    let planned =
        plan_review_parts("base", "head", &files, limits, &leg, "", false, false).unwrap();
    assert!(planned.manifest.parts.len() > 1);
    assert!(planned.patches.iter().all(|patch| patch.len() <= cap));
    let delivered: Vec<_> = planned
        .patches
        .iter()
        .flat_map(|patch| std::str::from_utf8(patch).unwrap().split_inclusive('\n'))
        .filter(|line| line.starts_with('+'))
        .collect();
    assert_eq!(delivered, lines);
}

/// A stopped seat must leave evidence and pass the same scoped request to its successor.
#[cfg(unix)]
#[test]
fn large_review_moves_a_silent_part_to_the_next_leg() {
    use pg_worker_core::run::{group::Confinement, supervise::Config, supervisor::SupervisorCfg};
    let work = tempfile::tempdir().unwrap();
    let state = work.path().join("state");
    let supervisor = pg_worker_core::run::supervisor::Supervisor::new(SupervisorCfg::new(Config {
        state_dir: state.clone(),
        confinement: Confinement::Plain,
        ..Config::default()
    }))
    .unwrap();
    let runs = crate::runs::Runs::new(std::sync::Arc::new(supervisor));
    let first = json!({"id":"fixture-first", "harness":"opencode", "model":"first", "family":"f", "first_output_seconds":1});
    let next = json!({"id":"fixture-next", "harness":"opencode", "model":"next", "family":"f"});
    let route = json!({"first_leg":first, "legs":[first,next]});
    let mut args = json!({"role":"review","prompt":"review","wait_seconds":15,"card":{}})
        .as_object()
        .unwrap()
        .clone();
    args.insert(crate::seat_fallback::FLAG.into(), json!(true));
    let mut scopes = fixture_scopes();
    scopes.limits.max_attempts_per_part = 2;
    let mut requests = Vec::new();
    let result = crate::review_part_executor::run(
        &runs,
        &state,
        &args,
        "local",
        &json!("review"),
        &route,
        &first,
        work.path(),
        false,
        &scopes,
        &mut |_: &Path, request: &Value| {
            requests.push(request.clone());
            let script = if request["leg"] == first {
                "exec sleep 120"
            } else {
                "exit 1"
            };
            Ok(LaunchSpec {
                max_request_tokens: None,
                split_inline_diff: false,
                argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
                cwd: work.path().into(),
                env: Default::default(),
                stdin: Some("review".into()),
                prompt: Some("review".into()),
                warnings: None,
                events: None,
            })
        },
    )
    .unwrap_or_else(|error| panic!("{}", error.into_error_data().message));
    for request in &requests {
        let id = request["run_id"].as_str().unwrap();
        runs.supervisor.cancel(id);
        assert!(runs
            .supervisor
            .wait_finished(id, std::time::Duration::from_secs(15)));
    }
    for scope in [
        &scopes.plan.manifest.parts[0],
        &scopes.plan.manifest.parts[1],
    ] {
        let scoped: Vec<_> = requests
            .iter()
            .filter(|r| r["card"]["diff_ref"]["paths"] == json!(scope.paths))
            .collect();
        assert_eq!(scoped.len(), 2, "{result}");
        assert_eq!(scoped[0]["leg"], first);
        assert_eq!(scoped[1]["leg"], next);
        assert_eq!(scoped[0]["prompt"], scoped[1]["prompt"]);
        let record = crate::records::read_record(&state, &scoped[0]["run_id"])
            .unwrap_or_else(|error| panic!("{}", error.into_error_data().message));
        assert_eq!(record["status"], "stalled");
        assert!(
            record["events"].as_array().unwrap().iter().any(|event| {
                event["event"] == "review_first_output_timeout"
                    && event["leg"] == "fixture-first"
                    && event["patch_bytes"].as_u64().unwrap_or_default() > 0
            }),
            "{record}"
        );
    }
}
