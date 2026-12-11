use super::*;

fn exercise_failover(first_command: &str, startup_fault: &str) -> serde_json::Value {
    let mut fixture = Fixture::new("exit 1", json!("review"), &[]);
    let leg = |id, model, family| json!({"id":id,"harness":"claude","model":model,"family":family});
    let first = leg("agy-gemini-4-hydrogen-high", "fixture-first", "google");
    let alternate = leg("claude-sonnet", "fixture-alternate", "anthropic");
    let deepseek = leg(
        "opencode-go-deepseek-v4-flash",
        "fixture-deepseek",
        "deepseek",
    );
    let glm = leg("opencode-go-glm-5.3-flash", "fixture-glm", "zhipu");
    let plan = json!({
        "first_leg":first, "legs":[first,alternate,deepseek,glm], "review_seats":[first],
        "smart_review_candidates":[first["id"],alternate["id"]], "reasons":["smart_review_seat"]
    });
    let state = fixture.state.path();
    std::fs::write(
        state.join("route"),
        format!(
            "#!/bin/sh\nprintf '%s' {}\n",
            shell_quote(&plan.to_string())
        ),
    )
    .unwrap();
    let launch = |command| json!({"argv":["/bin/sh","-c",command],"cwd":state,"env":{},"prompt":"review","stdin":"review"});
    let frame = json!({"type":"result","is_error":false,"result":"FILES READ: src/lib.rs\nVERDICT: REQUEST_CHANGES"});
    let passing_command = format!("printf '%s\\n' {}", shell_quote(&frame.to_string()));
    let missing = json!({"argv":[state.join("missing-review-client")],"cwd":state,
                         "env":{},"prompt":"review","stdin":"review"});
    std::fs::write(
        state.join("launch"),
        format!(
            r#"#!/bin/sh
request=$(cat)
case "$request" in
  *fixture-first*) printf '%s' {first};;
  *fixture-alternate*)
    if [ {fault} = archive ]; then
        run=$(printf '%s' "$request" | sed -nE 's/.*"run_id"[[:space:]]*:[[:space:]]*"(run-[a-zA-Z0-9]+)".*/\1/p')
        test -n "$run" || exit 2
        test -f {state}/runs/"$run"/live.log || exit 3
        mkdir {state}/runs/"$run"/live-attempt-1.log || exit 4
    fi
    printf '%s' {alternate};;
  *) printf '%s' {other};;
esac
"#,
            first = shell_quote(&launch(first_command).to_string()),
            other = shell_quote(&launch(passing_command.as_str()).to_string()),
            alternate = if startup_fault == "process" {
                shell_quote(&missing.to_string())
            } else {
                shell_quote(&launch(passing_command.as_str()).to_string())
            },
            fault = shell_quote(startup_fault),
            state = shell_quote(state.to_str().unwrap()),
        ),
    )
    .unwrap();
    payload(fixture.call("spawn", json!({
        "prompt":"review","card":{"x":1},"role":"review","writer_families":["openai"],"wait_seconds":10,"verbose":true
    })))
}

#[test]
fn timed_out_or_stalled_smart_reviews_retry_an_independent_family() {
    for command in [
        "exit 124",
        "printf 'stalled\\n' >&2; exit 1",
        "printf 'max_time\\n' >&2; exit 1",
    ] {
        let run = exercise_failover(command, "none");
        assert_eq!(run["status"], "completed", "{command}: {run}");
        assert_eq!(run["attempts"][0]["leg"]["family"], "google", "{run}");
        assert_eq!(run["chosen_leg"]["family"], "anthropic", "{run}");
        assert_eq!(run["attempts"].as_array().unwrap().len(), 2, "{run}");
    }
}

#[test]
fn a_retry_that_cannot_start_keeps_the_pair_and_first_attempt() {
    for startup_fault in ["archive", "process"] {
        // The live log is materialized on output, so give the exhausted seat a
        // reply without a verdict. The archive collision must then hit rename.
        let run = exercise_failover("printf 'incomplete review\\n'; exit 1", startup_fault);
        assert_eq!(run["status"], "failed", "{startup_fault}: {run}");
        assert_eq!(run["attempts"][0]["skip_reason"], "harness exit 1", "{run}");
        assert_eq!(run["attempts"][1]["leg"]["family"], "anthropic", "{run}");
        assert_eq!(
            run["attempts"][1]["status"],
            if startup_fault == "archive" {
                "skipped"
            } else {
                "failed"
            },
            "{run}",
        );
        assert_eq!(
            run["attempts"][1]["skip_reason"],
            if startup_fault == "archive" {
                "could not archive review attempt log"
            } else {
                "spawn failed: NotFound"
            },
            "{run}",
        );
        let pair = &run["seat_fallback"];
        assert!(pair["seat_group"].is_string(), "{run}");
        assert_eq!(pair["groups"].as_array().unwrap().len(), 2, "{pair}");
    }
}
