use super::*;
use serde_json::Value;
use std::{fs, path::Path};

/// Build an isolated Git comparison for the Muse seat and its eventual replacement.
pub(super) fn comparison() -> (tempfile::TempDir, String, String) {
    let repo = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let output = pg_worker_core::git_test_support::command(repo.path())
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.test",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-q"]);
    fs::write(repo.path().join("caller.rs"), "old").unwrap();
    git(&["add", "caller.rs"]);
    git(&["commit", "-qm", "base"]);
    let base = git(&["rev-parse", "HEAD"]);
    fs::write(repo.path().join("caller.rs"), "new").unwrap();
    git(&["commit", "-qam", "head"]);
    let head = git(&["rev-parse", "HEAD"]);
    let stamp = repo.path().join(".git/fast-checks");
    fs::create_dir_all(&stamp).unwrap();
    fs::write(stamp.join(&head), "green").unwrap();
    (repo, base, head)
}

fn install_plan(fixture: &Fixture, repo: &Path, next: &Value, prelude: &str) {
    let mut muse: Value = serde_json::from_str(include_str!("../../muse-leg.json")).unwrap();
    muse["first_output_seconds"] = json!(1);
    let plan = json!({"first_leg":muse,"legs":[muse,next],"review_seats":[muse,next],"skipped":[]});
    fs::write(
        fixture.state.path().join("route"),
        format!(
            "#!/bin/sh\nprintf '%s' {}\n",
            shell_quote(&plan.to_string())
        ),
    )
    .unwrap();
    let answer =
        json!({"type":"result","is_error":false,"result":"FILES READ: caller.rs\nVERDICT: PASS"});
    let script = format!(
        "{prelude}\nprintf '%s\\n' {}",
        shell_quote(&answer.to_string())
    );
    let env = if next["harness"] == "opencode" {
        crate::common::opencode_review_env(fixture.state.path())
    } else {
        json!({})
    };
    let fallback = json!({"argv":["/bin/sh","-ec",script],"cwd":repo,"env":env,
        "prompt":"review","stdin":"review","warnings":null,"events":null});
    fs::write(
        fixture.state.path().join("launch"),
        format!(
            "#!/bin/sh\nprintf '%s' {}\n",
            shell_quote(&fallback.to_string())
        ),
    )
    .unwrap();
}

fn dispatch(fixture: &mut Fixture, repo: &Path, base: &str, head: &str, seats: bool) -> Value {
    payload(fixture.call(
        "spawn",
        json!({
            "role":"review","writer_families":["gpt"],"prompt":"review","verbose":true,
            "wait_seconds":10,"seats":seats,
            "card":{"estimate_tokens":1000,"diff_ref":{"repo":repo,"base":base,"head":head}}
        }),
    ))
}

#[test]
fn muse_incomplete_exit_and_first_output_timeout_fall_through() {
    for (script, reason) in [
        ("exit 2", "muse_exit"),
        ("exit 0", "muse_no_terminal_answer"),
        ("exec sleep 20", "muse_timeout"),
    ] {
        let (repo, base, head) = comparison();
        let mut fixture = Fixture::with_muse(&format!("#!/bin/sh\n{script}\n"));
        let next = json!({"id":"fallback","harness":"claude","model":"fixture-model","family":"anthropic"});
        install_plan(&fixture, repo.path(), &next, "");
        let record = dispatch(&mut fixture, repo.path(), &base, &head, false);
        assert_eq!(record["attempts"][0]["skip_reason"], reason, "{record}");
        assert_eq!(
            record["chosen_leg"],
            super::bounded_choice(next),
            "{record}"
        );
        assert_eq!(record["status"], "completed", "{record}");
    }
}

#[test]
fn muse_fallback_cannot_pass_after_dirtying_its_pinned_checkout() {
    let (repo, base, head) = comparison();
    let mut fixture = Fixture::with_muse("#!/bin/sh\nexit 2\n");
    let next =
        json!({"id":"fallback","harness":"claude","model":"fixture-model","family":"anthropic"});
    install_plan(&fixture, repo.path(), &next, "printf changed > caller.rs");
    let record = dispatch(&mut fixture, repo.path(), &base, &head, false);
    assert_eq!(record["status"], "failed", "{record}");
    assert_eq!(record["reason"], "review_checkout_verification_failed");
    assert!(record["review_binding_error"].is_string());
    assert_eq!(
        fs::read_to_string(repo.path().join("caller.rs")).unwrap(),
        "new"
    );
}

/// The fake Muse refuses to answer from the source checkout or from another head.
fn muse_answer(repo: &Path, head: &str, verdict: &str) -> String {
    let event = json!({"payload_type":"run.terminal.completed","payload":{
        "terminal":"completed","text":format!("HEAD: {head}\nFILES READ: caller.rs\nTEST_GAMING: no\nVERDICT: {verdict}")
    }});
    format!("#!/bin/sh\n[ \"$PWD\" != {} ] || exit 3\n[ \"$(git rev-parse HEAD)\" = '{head}' ] || exit 4\nprintf '%s\\n' {}\n",
        shell_quote(&repo.to_string_lossy()),shell_quote(&event.to_string()))
}

#[test]
fn muse_finish_records_pass_accept_and_request_changes_in_the_pinned_clone() {
    let (repo, base, head) = comparison();
    for (verdict, expected) in [
        ("PASS", "pass"),
        ("ACCEPT", "pass"),
        ("REQUEST_CHANGES", "fail"),
    ] {
        let mut fixture = Fixture::with_muse(&muse_answer(repo.path(), &head, verdict));
        let next = json!({"id":"subq","harness":"opencode","model":"fixture-subq","family":"subq"});
        install_plan(&fixture, repo.path(), &next, "");
        let record = dispatch(&mut fixture, repo.path(), &base, &head, false);
        assert_eq!(record["status"], "completed", "{record}");
        assert_eq!(record["verdict"], expected, "{record}");
        assert_eq!(record["completion"]["head_sha"], head);
        assert_ne!(record["review_checkout"], json!(repo.path()));
        assert_eq!(record["chosen_leg"]["harness"], "muse");
    }
}

#[test]
fn muse_two_seat_spawn_saves_the_pinned_receipts() {
    let (repo, base, head) = comparison();
    let mut fixture = Fixture::with_muse(&muse_answer(repo.path(), &head, "ACCEPT"));
    let next = json!({"id":"subq","harness":"opencode","model":"fixture-subq","family":"subq"});
    install_plan(&fixture, repo.path(), &next, "");
    let group = dispatch(&mut fixture, repo.path(), &base, &head, true);
    assert_eq!(group["status"], "completed", "{group}");
    let seats = group["seats"].as_array().unwrap();
    assert_eq!(seats.len(), 2);
    for (seat, family) in seats.iter().zip(["meta", "subq"]) {
        assert_eq!(seat["head_sha"], head);
        assert_eq!(seat["chosen_leg"]["family"], family);
        assert_ne!(seat["review_checkout"], json!(repo.path()));
    }
    let receipt: Value = serde_json::from_slice(
        &fs::read(
            fixture
                .state
                .path()
                .join("seat-groups")
                .join(format!("{}.json", group["seat_group"].as_str().unwrap())),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        receipt["runs"],
        json!([seats[0]["run_id"], seats[1]["run_id"]])
    );
}
