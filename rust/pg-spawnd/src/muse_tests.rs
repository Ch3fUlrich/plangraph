use super::*;

/// A temp directory inside the checkout falls back to the next safe root.
#[test]
fn temp_root_uses_external_fallback() {
    let checkout = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let inside = checkout.path().join("temp");
    std::fs::create_dir(&inside).unwrap();
    assert_eq!(
        temp_root_from(checkout.path(), [inside.clone(), home.path().to_owned()])
            .ok()
            .unwrap(),
        home.path().canonicalize().unwrap()
    );
    assert!(temp_root_from(checkout.path(), [inside]).is_err());
}

#[path = "muse_reservation_tests.rs"]
mod reservation;

fn seat(id: &str, family: &str) -> Value {
    json!({"id":id,"harness":"opencode","model":id,"family":family})
}

const SUBQ: &str = "opencode-go-subq-savant";
const DEEPSEEK: &str = "opencode-go-deepseek-v4-flash";
const OPENCODE_MUSE: &str = "opencode-go-muse-ember";

#[test]
fn muse_writer_null_cwd_uses_the_card_checkout() {
    for (cwd, card, expected) in [
        (
            json!(null),
            json!({"cwd":"card-checkout","repo":"repo-checkout"}),
            "card-checkout",
        ),
        (
            json!(null),
            json!({"cwd":null,"repo":"repo-checkout"}),
            "repo-checkout",
        ),
        (
            json!("explicit-checkout"),
            json!({"cwd":"card-checkout"}),
            "explicit-checkout",
        ),
    ] {
        let args = json!({"cwd":cwd,"card":card});
        assert_eq!(
            crate::runs::muse_writer_checkout(
                args.as_object().unwrap(),
                PathBuf::from("daemon-checkout")
            ),
            PathBuf::from(expected)
        );
    }
}

#[test]
fn muse_review_environment_keeps_build_tools_and_drops_unrelated_keys() {
    for name in [
        "CARGO_TARGET_DIR",
        "CARGO_BUILD_BUILD_DIR",
        "CARGO_HOME",
        "RUSTUP_HOME",
        "RUSTC_WRAPPER",
        "SCCACHE_DIR",
        "SCCACHE_ALLOW_INCREMENTAL",
    ] {
        assert!(review_env(name), "{name}");
    }
    assert!(!review_env("UNRELATED_API_KEY"));
}

#[cfg(unix)]
#[test]
fn muse_probe_checks_the_acknowledgement_and_reports_refusals() {
    let state = tempfile::tempdir().unwrap();
    let executable = state.path().join("muse");
    for (event, code, ok, reason) in [
        (
            json!({"payload_type":"run.terminal.completed","payload":{"terminal":"completed","text":"MUSE_PROBE_OK"}}),
            0,
            true,
            "served",
        ),
        (
            json!({"payload_type":"run.terminal.completed","payload":{"terminal":"completed","text":"another reply"}}),
            0,
            false,
            "no_probe_answer",
        ),
        (
            json!({"payload_type":"run.terminal.failed","payload":{"terminal":"failed","reason":"HTTP 401 Unauthorized"}}),
            1,
            false,
            "muse_auth_required",
        ),
    ] {
        pg_worker_core::executable_test_support::write_executable(&executable, format!(
            "#!/bin/sh\ncase \" $* \" in *' --disable-shell '*) ;; *) exit 2;; esac\nprintf '%s\\n' '{event}'\nexit {code}\n"
        ));
        let row = probe_executable(Some(executable.clone()), Duration::from_secs(5));
        assert_eq!(row["ok"], ok, "{row}");
        assert_eq!(row["reason"], reason, "{row}");
    }
    pg_worker_core::executable_test_support::write_executable(
        &executable,
        "#!/bin/sh\nexec sleep 20\n",
    );
    let row = probe_executable(Some(executable), Duration::from_millis(50));
    assert_eq!(row["ok"], false);
    assert_eq!(row["reason"], "probe_failed_or_timed_out");
}

#[test]
fn muse_is_the_first_fallback_slot_when_its_native_leg_is_routed() {
    let route = json!({"legs":[seat(OPENCODE_MUSE,"muse"),leg(),seat(SUBQ,"subq")]});
    let plans = crate::seat_fallback::seat_plans(&route)
        .map_err(|e| e.into_error_data().message)
        .unwrap();
    assert_eq!(plans[0]["first_leg"], *leg());
    assert_eq!(plans[0]["legs"][1]["id"], OPENCODE_MUSE);
    assert_eq!(plans[1]["first_leg"]["id"], SUBQ);
}

#[test]
fn muse_pair_requires_a_second_family_and_uses_the_routed_substitute() {
    let args =
        json!({"role":"review","card":{"required_review_pair":true},"writer_families":["gpt"]});
    for (subq_present, substitute, reason, expected) in [
        (true, true, None, Some(SUBQ)),
        (false, true, Some("quota limited"), Some(DEEPSEEK)),
        (false, true, Some("provider_busy"), Some(DEEPSEEK)),
        (false, true, None, Some(DEEPSEEK)),
        (false, false, None, None),
    ] {
        let mut legs = vec![seat(OPENCODE_MUSE, "muse")];
        if substitute {
            legs.push(seat(DEEPSEEK, "deepseek"));
        }
        if subq_present {
            legs.push(seat(SUBQ, "subq"));
        }
        let skipped = if let Some(reason) = reason {
            json!([{"leg":SUBQ,"reason":reason}])
        } else {
            json!([])
        };
        let mut plan = json!({"legs":legs,"skipped":skipped,"review_seats":[]});
        extend_route(&mut plan, args.as_object().unwrap(), true);
        assert_eq!(plan["first_leg"], *leg());
        assert_eq!(plan["review_seats"][1]["id"].as_str(), expected);
        assert_eq!(
            plan["error"],
            if expected.is_some() {
                Value::Null
            } else {
                json!("verdict=MISSING second family")
            }
        );
        assert_eq!(plan["seat_coverage"][0]["covers"], json!(["gpt"]));
    }
}

#[test]
fn muse_pin_respects_no_fallthrough_and_skips_ineligible_cards() {
    for (selector, model, no_fallthrough) in [
        (leg()["id"].clone(), Value::Null, false),
        (Value::Null, leg()["model"].clone(), true),
    ] {
        let args = json!({"role":"review","card":{},"leg":selector,"model":model,"no_fallthrough":no_fallthrough});
        let mut plan = json!({"legs":[seat(SUBQ,"subq")],"review_seats":[]});
        extend_route(&mut plan, args.as_object().unwrap(), true);
        assert_eq!(plan["first_leg"], *leg());
        assert_eq!(
            plan["legs"].as_array().unwrap().len(),
            if no_fallthrough { 1 } else { 2 }
        );
    }
    for (card, benchmark, reason) in [
        (
            json!({"review_parts":true}),
            false,
            "gateway_witness_required",
        ),
        (
            json!({"witness_required":true}),
            false,
            "gateway_witness_required",
        ),
        (json!({"privacy":"sensitive"}), false, "sensitive_material"),
        (
            json!({"risk_tags":["secrets"]}),
            false,
            "sensitive_material",
        ),
        (json!({}), true, "benchmark_unmeasured"),
        (
            json!({"estimate_tokens":1_000_000}),
            false,
            "max_request_tokens",
        ),
    ] {
        let args = json!({"role":"review","card":card,"require_bench":benchmark});
        let mut plan = json!({"legs":[seat(SUBQ,"subq")],"review_seats":[]});
        extend_route(&mut plan, args.as_object().unwrap(), true);
        assert_eq!(plan["legs"], json!([seat(SUBQ, "subq")]));
        assert_eq!(plan["skipped"][0]["reason"], reason);
    }
}

#[test]
fn muse_dispatch_saves_every_dry_split_receipt_once() {
    let state = tempfile::tempdir().unwrap();
    let args = json!({"dry_run":true});
    let plan = json!({"review_seats":[leg(),seat(SUBQ,"subq")],
        "legs":[leg(),seat(SUBQ,"subq")]});
    let launch = |_: &crate::placement::Args, plan: Value| {
        Ok(if is_muse(&plan["first_leg"]) {
            json!({"seat_group":"fixture-group","status":"dry_run","manifest":{"head":"fixture"},"seats":[
                {"run_id":"part-a","status":"dry_run"},{"run_id":"part-b","status":"dry_run"}]})
        } else {
            json!({"run_id":"second","status":"dry_run"})
        })
    };
    let group = route::dispatch_seats_with(state.path(), args.as_object().unwrap(), &plan, launch)
        .map_err(|e| e.into_error_data().message)
        .unwrap();
    assert_eq!(group["status"], "dry_run");
    assert_eq!(group["joined_review_required"], true);
    let stored: Value = serde_json::from_slice(
        &std::fs::read(
            state
                .path()
                .join("seat-groups")
                .join(format!("{}.json", group["seat_group"].as_str().unwrap())),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(stored["runs"], json!(["part-a", "part-b", "second"]));
    assert!(route::dispatch_seats_with(
        state.path(),
        args.as_object().unwrap(),
        &json!({"review_seats":[leg()]}),
        |_, _| panic!("unpaired seat launched")
    )
    .is_err());
}

#[test]
fn muse_dispatch_retains_a_started_peer_when_the_other_slot_fails() {
    let state = tempfile::tempdir().unwrap();
    let plan = json!({"review_seats":[leg(),seat(SUBQ,"subq")],
        "legs":[leg(),seat(SUBQ,"subq")]});
    let group = route::dispatch_seats_with(state.path(), &Default::default(), &plan, |_, plan| {
        if is_muse(&plan["first_leg"]) {
            Ok(json!({"run_id":"started","status":"running"}))
        } else {
            Err(crate::placement::parameter("fixture seat launch refused"))
        }
    })
    .map_err(|e| e.into_error_data().message)
    .unwrap();
    assert_eq!(group["incomplete"], true);
    assert_eq!(group["reason"], "fixture seat launch refused");
    assert_eq!(group["seats"][0]["run_id"], "started");
    let stored: Value = serde_json::from_slice(
        &std::fs::read(
            state
                .path()
                .join("seat-groups")
                .join(format!("{}.json", group["seat_group"].as_str().unwrap())),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(stored["incomplete"], true);
    assert_eq!(stored["runs"], json!(["started"]));
}
#[test]
fn muse_dispatch_advances_each_saturated_slot_to_its_substitute() {
    let state = tempfile::tempdir().unwrap();
    let subq = seat(SUBQ, "subq");
    let limits = json!({"legs":{(leg()["id"].as_str().unwrap()):1,(SUBQ):1}});
    let _muse = crate::seat_admission::reserve_now(state.path(), leg(), &limits)
        .ok()
        .flatten()
        .unwrap();
    let _subq = crate::seat_admission::reserve_now(state.path(), &subq, &limits)
        .ok()
        .flatten()
        .unwrap();
    let plan = json!({"review_seats":[leg(),subq],
        "legs":[leg(),seat("unlisted-meta","meta"),
                seat("opencode-meta-muse-ember","muse"),seat(OPENCODE_MUSE,"muse"),
                subq,seat("unlisted-subq","subq"),seat(DEEPSEEK,"deepseek")],
        "seat_admission":limits});
    let group = route::dispatch_seats_with(state.path(), &Default::default(), &plan, |_, plan| {
        Ok(json!({"run_id":plan["first_leg"]["id"],"status":"completed"}))
    })
    .map_err(|e| e.into_error_data().message)
    .unwrap();
    assert_eq!(group["seats"][0]["run_id"], OPENCODE_MUSE);
    assert_eq!(group["seats"][1]["run_id"], DEEPSEEK);
    assert_eq!(group["status"], "completed");
}

#[test]
fn muse_routes_ahead_of_both_opencode_paths_only_when_available() {
    let request =
        json!({"role":"review","card":{"estimate_tokens":1000},"writer_families":["gpt"]});
    let plan = json!({
        "legs":[{"id":"stronger","family":"google"},{"id":"opencode-go-muse-ember","family":"muse"},{"id":"opencode-meta-muse-ember","family":"muse"}],
        "review_seats":[{"id":"opencode-go-muse-ember","family":"muse"}],
        "seat_coverage":[{"leg":"opencode-go-muse-ember","covers":["gpt"]}]
    });
    let mut available = plan.clone();
    extend_route(&mut available, request.as_object().unwrap(), true);
    let ids: Vec<_> = available["legs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|leg| leg["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        [
            "stronger",
            "muse-ember-1.1",
            "opencode-go-muse-ember",
            "opencode-meta-muse-ember"
        ]
    );
    assert_eq!(available["review_seats"][0]["family"], "meta");
    assert_eq!(available["seat_coverage"][0]["leg"], "muse-ember-1.1");
    let mut missing = plan.clone();
    extend_route(&mut missing, request.as_object().unwrap(), false);
    assert_eq!(missing["legs"], plan["legs"]);
    assert_eq!(
        missing["skipped"],
        json!([{"leg":"muse-ember-1.1","reason":"client_missing"}])
    );
    for alias in ["meta", "muse"] {
        let request =
            json!({"role":"review","card":{"estimate_tokens":1000},"writer_families":[alias]});
        let mut excluded = plan.clone();
        extend_route(&mut excluded, request.as_object().unwrap(), true);
        assert_eq!(excluded["legs"], plan["legs"]);
    }
}

#[cfg(unix)]
#[test]
fn muse_spawn_renders_private_prompt_and_reads_a_fake_cli() {
    let temp = tempfile::tempdir().unwrap();
    let checkout = temp.path().join("checkout");
    std::fs::create_dir(&checkout).unwrap();
    let executable = temp.path().join("muse");
    pg_worker_core::executable_test_support::write_executable(
        &executable,
        r#"#!/bin/sh
test "$1 $2 $3 $4 $5 $6" = 'exec --model muse-ember-1.1 --reasoning-effort max --prompt-file' || exit 2
case "$TMPDIR/" in "$PWD/"*) exit 3;; esac
test "$(cat "$7")" = 'Read only.' || exit 4
printf '%s\n' '{"payload_type":"run.terminal.completed","payload":{"terminal":"completed","text":"VERDICT: ACCEPT"}}'
"#,
    );
    let run_id = pg_worker_core::run::record::new_run_id();
    let request =
        json!({"role":"review","cwd":checkout,"prompt":"Read only.","leg":leg(),"run_id":run_id});
    let mut launch = launch(temp.path(), &request, executable)
        .map_err(|error| error.into_error_data().message)
        .unwrap();
    let mut record = json!({});
    crate::runs::store_prompt(
        temp.path(),
        &run_id,
        &mut launch,
        &mut record,
        false,
        &Default::default(),
    )
    .map_err(|error| error.into_error_data().message)
    .unwrap();
    assert!(launch.stdin.is_none());
    let output = Command::new(&launch.argv[0])
        .args(&launch.argv[1..])
        .envs(&launch.env)
        .current_dir(&launch.cwd)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        pg_worker_core::review_split::parse_verdict_text(
            &pg_worker_core::muse::answer(&String::from_utf8(output.stdout).unwrap()).unwrap()
        ),
        Some(pg_worker_core::review_split::SeatVerdict::Pass)
    );
}

/// Silencing either primary still gives its required slot a routed substitute.
#[test]
fn alpha_regression_silent_muse_pair_primary_can_be_replaced() {
    let state = tempfile::tempdir().unwrap();
    let subq = seat(SUBQ, "subq");
    let fallback = seat(pg_worker_core::review_split::REQUIRED_LEGS[0].0[0], "muse");
    let mut plan = json!({"review_seats":[leg(),subq],
        "first_leg":leg(),"legs":[leg(),subq,fallback]});
    let records: Vec<_> = (0..3)
        .map(|index| {
            json!({
                "run_id":format!("run-{index}"),"role":"review","status":"failed",
                "reason":"muse_no_terminal_answer","chosen_leg":leg(),"ended":98.0+f64::from(index)
            })
        })
        .collect();
    crate::review_health::suppress_silent(&mut plan, &records, 100.0);
    assert_eq!(plan["review_seats"].as_array().unwrap().len(), 1);
    let args = json!({"dry_run":true});
    let group = route::dispatch_seats_with(
        state.path(),
        args.as_object().unwrap(),
        &plan,
        |_, route| Ok(json!({"run_id":route["first_leg"]["id"],"status":"dry_run"})),
    )
    .map_err(|error| error.into_error_data().message)
    .unwrap();
    assert_eq!(group["seats"][0]["run_id"], fallback["id"]);
    assert_eq!(group["seats"][1]["run_id"], subq["id"]);
}
