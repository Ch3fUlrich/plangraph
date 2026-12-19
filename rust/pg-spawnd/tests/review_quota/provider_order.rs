//! Quota fallback through the native review spawner.
use super::{json, payload, shell_quote, Fixture};

/// A paid Go cap moves the same review to an admitted free variant before other paid Go models.
#[test]
fn monthly_go_limit_retries_the_free_variant_in_the_same_run() {
    quota_tries_replacement(
        402,
        "opencode-go/muse-ember-1.1-free",
        "monthly usage limit",
        false,
    );
}

/// An upstream model at a second provider takes priority over switching model families.
#[test]
fn review_quota_retries_the_same_upstream_model_at_another_provider() {
    quota_tries_replacement(
        429,
        "fixture-provider/muse-ember-1.1-max",
        "HTTP 429",
        false,
    );
}

/// A capped subscription model is skipped when the route must use another family.
#[test]
fn monthly_go_limit_skips_other_paid_models_on_the_same_plan() {
    quota_tries_replacement(
        402,
        "fixture-provider/other-model",
        "monthly usage limit",
        true,
    );
}

/// Check the native spawner through its launch path with a fixed admitted route.
fn quota_tries_replacement(status: u16, alternative: &str, diagnostic: &str, skips_paid: bool) {
    let mut fixture = Fixture::new("exit 1", json!("review"), &[]);
    let paid = json!({"id":"muse-paid","harness":"opencode","model":"opencode-go/muse-ember-1.1-max","tier":"subscription","family":"muse"});
    let subq = json!({"id":"subq-paid","harness":"opencode","model":"opencode-go/subq-savant-1.4-max","tier":"subscription","family":"subq"});
    let replacement = json!({"id":"replacement","harness":"opencode","model":alternative,"tier":"subscription",
        "family":if skips_paid { "mimo" } else { "muse" }});
    let plan = json!({"first_leg":paid,"legs":[paid,subq,replacement],"skipped":[]});
    std::fs::write(
        fixture.state.path().join("route"),
        format!(
            "#!/bin/sh\nprintf '%s' {}\n",
            shell_quote(&plan.to_string())
        ),
    )
    .unwrap();
    let event = if status == 402 {
        json!({"type":"error","error":{"type":"provider.go-limit","status":402,
            "message":"OpenCode Go monthly usage limit reached. Switch to a free model, or turn on Extra Usage."}})
    } else {
        json!({"type":"error","error":{"status":status,"message":"rate limited"}})
    };
    let launch = |command: &str| {
        shell_quote(
            &json!({"argv":["/bin/sh","-c",command],"cwd":fixture.state.path(),
            "env":crate::common::opencode_review_env(fixture.state.path()),
            "prompt":"review","stdin":"review","warnings":null,"events":null})
            .to_string(),
        )
    };
    let limited = launch(&format!(
        "printf '%s\\n' {}",
        shell_quote(&event.to_string())
    ));
    let success = launch("printf 'FILES READ: src/lib.rs\\nVERDICT: PASS\\n'");
    std::fs::write(fixture.state.path().join("launch"), format!(
        "#!/bin/sh\nrequest=$(cat)\ncase \"$request\" in *opencode-go/muse-ember-1.1-max*) printf '%s' {limited};; *{alternative}*) printf '%s' {success};; *) exit 1;; esac\n"
    )).unwrap();
    let review = payload(fixture.call(
        "spawn",
        json!({"prompt":"review","card":{"x":1},
        "role":"review","writer_families":["openai"],"wait_seconds":120,"verbose":true}),
    ));
    assert_eq!(review["status"], "completed", "{review}");
    assert_eq!(
        review["chosen_leg"],
        super::bounded_choice(replacement),
        "{review}"
    );
    let page = pg_worker_core::run::lifecycle::page(fixture.state.path(), 0).unwrap();
    assert!(
        page["rows"].as_array().unwrap().iter().any(|row| {
            row["phase"] == "started"
                && row["attempts"]
                    .as_array()
                    .is_some_and(|rows| rows.len() == 1)
                && row["attempts"][0]["status"] == "running"
        }),
        "{page}"
    );
    let attempts = review["attempts"].as_array().unwrap();
    if skips_paid {
        assert_eq!(attempts.len(), 3, "{review}");
        assert_eq!(attempts[1]["leg"], super::bounded_choice(subq));
        assert_eq!(attempts[1]["skip_reason"], "opencode_go_monthly_limit");
    } else {
        assert_eq!(attempts.len(), 2, "{review}");
    }
    assert!(attempts[0]["skip_reason"]
        .as_str()
        .unwrap()
        .contains(diagnostic));
}
