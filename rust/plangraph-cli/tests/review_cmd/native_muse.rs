use super::*;
use serde_json::json;

const ROUTE_PREVIEW: &str = "supervisor:review-route\n";

struct ReviewFixture {
    _tmp: TempDir,
    command: Command,
    log: PathBuf,
    approval: PathBuf,
    head: String,
}

/// Configure the frontend with both native and legacy transports in an isolated checkout.
fn review_fixture(pair: bool) -> ReviewFixture {
    let (tmp, work, _, base) = init_repo_with_origin();
    fs::write(work.join("caller.rs"), "pub fn caller() {}\n").unwrap();
    git(&work, &["add", "caller.rs"]);
    git(&work, &["commit", "-m", "feature\n\nWriter: gpt run-1"]);
    let head = git(&work, &["rev-parse", "HEAD"]);
    let bin = tmp.path().join("bin");
    fs::create_dir(&bin).unwrap();
    let write = pg_worker_core::executable_test_support::write_executable;
    write(bin.join("muse"), "#!/bin/sh\nexit 1\n");
    write(
        bin.join("pg-spawnd"),
        r#"#!/bin/sh
case "$1" in
  review-route|review-parts)
    printf 'supervisor:%s\n' "$1" >> "$MUSE_FIXTURE_LOG"
    cat >/dev/null;;
  *) exit 2;;
esac
case "$1" in
  review-route) printf '%s\n' "$MUSE_FIXTURE_ROUTE";;
  review-parts) printf '%s\n' "$MUSE_FIXTURE_SEATS";;
esac
"#,
    );
    let python = bin.join("fixture-python");
    write(
        python.clone(),
        r#"#!/bin/sh
if [ "$1" = -P ] && [ "$2" = -m ] && [ "$3" = plangraph.spawner.cli ]; then
    case " $* " in
      *' route '*) printf 'legacy:route\n' >> "$MUSE_FIXTURE_LOG"; printf '%s\n' "$MUSE_FIXTURE_LEGACY_ROUTE";;
      *' spawn '*)
        case " $* " in
          *' --leg '*) printf 'legacy:replace\n' >> "$MUSE_FIXTURE_LOG"; printf '%s\n' "$MUSE_FIXTURE_REPLACEMENT";;
          *) printf 'legacy:spawn\n' >> "$MUSE_FIXTURE_LOG"; printf '%s\n' "$MUSE_FIXTURE_LEGACY_SEATS";;
        esac;;
      *) exit 2;;
    esac
else
    if [ "$1" = -P ] && [ "$2" = -c ]; then
      case "$3" in
        *'from plangraph.planner.seats import seat_family'*) printf 'keeper:seat-family\n' >> "$MUSE_FIXTURE_LOG";;
      esac
    fi
    exec "$MUSE_FIXTURE_PYTHON" "$@"
fi
"#,
    );
    let path = std::env::var_os("PATH").unwrap_or_default();
    let path =
        std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&path))).unwrap();
    let log = tmp.path().join("transport.log");
    let approval = tmp.path().join("approval.txt");
    let state = tmp.path().join("state");
    let mut command = Command::new(plangraph_bin());
    command
        .args([
            "review",
            "--repo",
            work.to_str().unwrap(),
            "--base",
            &base,
            "--head",
            &head,
            "--approval",
            approval.to_str().unwrap(),
            "--state",
            state.to_str().unwrap(),
            "--no-fetch",
        ])
        .env_remove("PLANGRAPH_SPAWNER_CMD")
        .env("PATH", &path)
        .env("PG_SPAWND_PYTHON", &python)
        .env("MUSE_FIXTURE_PYTHON", test_python::command().get_program())
        .env("MUSE_FIXTURE_LOG", &log)
        .env("PYTHONPATH", repo_root().join("src"))
        .env("XDG_STATE_HOME", tmp.path().join("site-state"));
    if pair {
        command.arg("--seats");
    }
    ReviewFixture {
        _tmp: tmp,
        command,
        log,
        approval,
        head,
    }
}

fn muse_leg() -> Value {
    json!({"id":"muse-ember-1.1","harness":"muse","family":"meta","tool_mode":"tools"})
}

fn opencode_leg() -> Value {
    json!({"id":"opencode-muse","harness":"opencode","family":"muse","tool_mode":"tools"})
}

fn second_leg() -> Value {
    json!({"id":"subq","harness":"opencode","family":"subq","tool_mode":"tools"})
}

fn route(leg: &Value, second: &Value) -> Value {
    json!({"first_leg":leg,"legs":[leg,second],"review_seats":[leg,second]})
}

fn dry_seats(first: &Value, second: &Value) -> Value {
    json!({"seats":[
        {"run_id":"run-first","status":"dry_run","chosen_leg":first},
        {"run_id":"run-second","status":"dry_run","chosen_leg":second}
    ]})
}

fn passing_seat(id: &str, leg: &Value, head: &str) -> Value {
    json!({"run_id":id,"status":"completed","exit_code":0,"chosen_leg":leg,
        "stdout_tail":format!("HEAD: {head}\nFILES READ: caller.rs\nTEST_GAMING: no\nVERDICT: PASS\n")})
}

/// Exercise both transports and validate the returned pair against the Keeper family table.
#[test]
fn review_uses_muse_seats_or_falls_back_when_the_supervisor_is_unavailable() {
    let mut fixture = review_fixture(true);
    fixture.command.arg("--dry-run");
    let muse = muse_leg();
    let opencode = opencode_leg();
    let second = second_leg();
    for (preview, legacy_first, dispatch) in [
        (
            route(&muse, &second),
            &opencode,
            "supervisor:review-parts\n",
        ),
        (
            json!({"supervisor_unavailable":true}),
            &opencode,
            "legacy:route\nlegacy:spawn\n",
        ),
        (
            json!({"supervisor_unavailable":true}),
            &muse,
            "legacy:route\nlegacy:spawn\n",
        ),
    ] {
        fs::write(&fixture.log, "").unwrap();
        let result = fixture
            .command
            .env("MUSE_FIXTURE_ROUTE", preview.to_string())
            .env("MUSE_FIXTURE_SEATS", dry_seats(&muse, &second).to_string())
            .env(
                "MUSE_FIXTURE_LEGACY_ROUTE",
                route(legacy_first, &second).to_string(),
            )
            .env(
                "MUSE_FIXTURE_LEGACY_SEATS",
                dry_seats(legacy_first, &second).to_string(),
            )
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(
            fs::read_to_string(&fixture.log).unwrap(),
            format!("{ROUTE_PREVIEW}{dispatch}keeper:seat-family\n")
        );
    }
}

/// A legacy route can select Muse as a replacement without changing transport.
#[test]
fn review_keeps_a_legacy_muse_replacement_on_the_legacy_transport() {
    let mut fixture = review_fixture(false);
    let (first, muse, second) = (opencode_leg(), muse_leg(), second_leg());
    let mut legacy_route = route(&first, &second);
    legacy_route["legs"] = json!([first, muse, second]);
    let original = json!({"seats":[
        {"run_id":"run-first","status":"failed","exit_code":1,"chosen_leg":first}
    ]});
    let replacement = passing_seat("run-replacement", &muse, &fixture.head);
    let result = fixture
        .command
        .env("MUSE_FIXTURE_ROUTE", r#"{"supervisor_unavailable":true}"#)
        .env("MUSE_FIXTURE_LEGACY_ROUTE", legacy_route.to_string())
        .env("MUSE_FIXTURE_LEGACY_SEATS", original.to_string())
        .env("MUSE_FIXTURE_REPLACEMENT", replacement.to_string())
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(fixture.approval.is_file());
    assert_eq!(
        fs::read_to_string(&fixture.log).unwrap(),
        format!("{ROUTE_PREVIEW}legacy:route\nlegacy:spawn\nlegacy:replace\n")
    );
}

/// Passing individual verdicts cannot approve a group that requires complete joined evidence.
#[test]
fn review_refuses_incomplete_or_unjoined_native_seats_before_evaluation() {
    let mut fixture = review_fixture(true);
    let (muse, second) = (muse_leg(), second_leg());
    fixture
        .command
        .env("MUSE_FIXTURE_ROUTE", route(&muse, &second).to_string());
    let complete = json!({"seat_group":"seats-fixture","seats":[
        passing_seat("run-first", &muse, &fixture.head),
        passing_seat("run-second", &second, &fixture.head)
    ]});
    let control = fixture
        .command
        .env("MUSE_FIXTURE_SEATS", complete.to_string())
        .output()
        .unwrap();
    assert!(
        control.status.success(),
        "{}",
        String::from_utf8_lossy(&control.stderr)
    );
    fs::remove_file(&fixture.approval).expect("unflagged receipt should have approved the head");

    for field in ["incomplete", "joined_review_required"] {
        let mut flagged = complete.clone();
        flagged[field] = json!(true);
        let result = fixture
            .command
            .env("MUSE_FIXTURE_SEATS", flagged.to_string())
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert_eq!(result.status.code(), Some(2), "{field}: {stderr}");
        assert!(
            stderr.contains(
                "native review seat group seats-fixture requires complete joined evidence"
            ),
            "{field}: {stderr}"
        );
        assert!(
            !fixture.approval.exists(),
            "{field} receipt approved the head"
        );
    }
}

/// An ordinary dispatch must return exactly one record before it can approve.
#[test]
fn review_rejects_zero_or_multiple_records_for_an_ordinary_slot() {
    let mut fixture = review_fixture(false);
    let muse = muse_leg();
    let second = second_leg();
    let first = passing_seat("run-first", &muse, &fixture.head);
    let extra = passing_seat("run-extra", &second, &fixture.head);
    fixture
        .command
        .env("MUSE_FIXTURE_ROUTE", route(&muse, &second).to_string());
    for rows in [vec![], vec![first.clone(), extra]] {
        let result = fixture
            .command
            .env("MUSE_FIXTURE_SEATS", json!({"seats": rows}).to_string())
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(2), "{result:?}");
        assert!(String::from_utf8_lossy(&result.stderr).contains("expected 1 run record"));
        assert!(!fixture.approval.exists());
    }
}
