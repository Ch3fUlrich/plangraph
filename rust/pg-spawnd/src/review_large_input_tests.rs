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
        omitted: false,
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
        &mut |_: &Path, request: &mut Value| {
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

/// A full leg records work already started and keeps the remaining manifest resumable.
#[cfg(unix)]
#[test]
fn large_review_starts_available_seats_and_defers_the_rest() {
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
    let mut scopes = fixture_scopes();
    scopes.plan.manifest.parts.truncate(1);
    scopes.plan.patches.truncate(1);
    scopes
        .plan
        .manifest
        .parts
        .resize(1001, scopes.plan.manifest.parts[0].clone());
    scopes
        .plan
        .patches
        .resize(1001, scopes.plan.patches[0].clone());
    let leg = json!({"id":"fixture","harness":"opencode","model":"m","family":"f"});
    let route = json!({
        "first_leg":leg, "legs":[leg],
        "seat_admission":{"queue_wait_seconds":0,"legs":{"fixture":2}}
    });
    let args = json!({"role":"review","prompt":"review","wait_seconds":0,"card":{}})
        .as_object()
        .unwrap()
        .clone();
    let mut launched = Vec::new();
    let result = crate::review_part_executor::run(
        &runs,
        &state,
        &args,
        "local",
        &json!("review"),
        &route,
        &leg,
        work.path(),
        false,
        &scopes,
        &mut |_, request| {
            let id = request["run_id"].as_str().unwrap();
            launched.push(id.to_owned());
            Ok(LaunchSpec {
                argv: vec!["sleep".into(), "20".into()],
                cwd: work.path().into(),
                env: Default::default(),
                stdin: Some("review".into()),
                prompt: Some("review".into()),
                warnings: None,
                events: None,
                max_request_tokens: None,
                split_inline_diff: false,
            })
        },
    );
    for id in &launched {
        runs.supervisor.cancel(id);
        assert!(runs
            .supervisor
            .wait_finished(id, std::time::Duration::from_secs(5)));
    }
    let result = result.unwrap_or_else(|error| panic!("{}", error.into_error_data().message));
    assert_eq!(launched.len(), 2);
    assert_eq!(result["seats"][0]["run_id"], launched[0]);
    assert_eq!(result["seats"][1]["run_id"], launched[1]);
    assert_eq!(result["unstarted_groups"], 999);
    let attempts = result["part_attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 1001);
    assert!(attempts[2..].iter().all(|part| part == &json!([])));
    assert_eq!(result["incomplete"], true);
    assert_eq!(result["reason"], "review_parts_waiting_for_slots");
}

/// The seat's context budget depends on its scope, even with thousands of siblings.
#[test]
fn large_tool_review_attaches_only_the_assigned_scope() {
    let scopes = fixture_scopes();
    let mut manifest = scopes.plan.manifest;
    manifest.parts.resize(1001, manifest.parts[1].clone());
    let part = crate::review_part_scope::PartDispatch {
        group: "fixture",
        manifest: &manifest,
        digest: "fixture-digest",
        index: 0,
        bytes: b"scoped patch",
        inline: false,
    };
    let mut launch = LaunchSpec {
        argv: vec!["fixture".into()],
        cwd: std::path::PathBuf::new(),
        env: Default::default(),
        stdin: Some("Review the contract.".into()),
        prompt: Some("Review the contract.".into()),
        warnings: None,
        events: None,
        max_request_tokens: Some(400),
        split_inline_diff: false,
    };
    crate::review_part_scope::attach(&part, &mut launch, &Value::Null, "run-fixture", true)
        .unwrap_or_else(|error| panic!("{}", error.into_error_data().message));
    let prompt = launch.prompt.unwrap();
    assert!(prompt.contains("1/1001") && prompt.contains("a/x"));
    assert!(!prompt.contains("b/y"));
    assert_eq!(launch.stdin.as_deref(), Some(prompt.as_str()));
}

/// A chatty seat still hits its wall clock, and a partial verdict cannot count.
#[cfg(unix)]
#[test]
fn wall_clock_timeout_records_the_attempt_and_tries_the_next_leg() {
    let work = tempfile::tempdir().unwrap();
    let state = work.path().join("state");
    let runs = super::executor_tests::fixture_runs(&state);
    let scopes = fixture_scopes();
    let first = json!({"id":"first","harness":"opencode","model":"first","family":"f",
        "first_output_seconds":5,"review_limits":{"wall_clock_seconds":1}});
    let next = json!({"id":"next","harness":"opencode","model":"next","family":"f"});
    let route = json!({"first_leg":first,"legs":[first,next]});
    let mut args = json!({"role":"review","prompt":"review","wait_seconds":8,"card":{}})
        .as_object()
        .unwrap()
        .clone();
    args.insert(crate::seat_fallback::FLAG.into(), json!(true));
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
        &mut |_, request| {
            requests.push(request.clone());
            let script = if request["leg"] == first {
                "printf 'still exploring\\nVERDICT: REQUEST_CHANGES\\n'; exec sleep 120"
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
        if !runs
            .supervisor
            .wait_finished(id, std::time::Duration::from_secs(1))
        {
            runs.supervisor.cancel(id);
            let _ = runs
                .supervisor
                .wait_finished(id, std::time::Duration::from_secs(5));
        }
    }
    assert_eq!(requests.len(), 4, "{result}");
    assert_eq!(result["passed"], false);
    for (index, part) in scopes.plan.manifest.parts.iter().enumerate() {
        let attempts: Vec<_> = requests
            .iter()
            .filter(|r| r["card"]["diff_ref"]["paths"] == json!(part.paths))
            .collect();
        assert_eq!(attempts.len(), 2);
        assert_eq!(attempts[1]["leg"], next);
        let record = crate::records::read_record(&state, &attempts[0]["run_id"])
            .unwrap_or_else(|error| panic!("{}", error.into_error_data().message));
        let timeout = &record["review_timeout"];
        assert_eq!(record["status"], "timeout", "{record}");
        assert_eq!(timeout["kind"], "wall_clock");
        assert_eq!(timeout["leg"], "first");
        assert_eq!(timeout["part"], json!(index + 1));
        assert!(timeout["elapsed_ms"].as_u64().unwrap() >= 1000);
        assert!(timeout["last_activity"].as_f64().unwrap() > 0.0);
        assert!(crate::review_split::seat_verdict(&state, &record).is_none());
    }
}
