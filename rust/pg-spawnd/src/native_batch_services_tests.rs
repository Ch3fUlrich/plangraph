use super::*;
use pg_worker_core::executable_test_support::write_private_executable;
use std::fs;

const HEAD: &str = "1111111111111111111111111111111111111111";
const LEASE: &str = "2099-01-01T00:00:00Z";

fn fixture(path: &Path) -> Services {
    Services {
        repo: "demo/repo".into(),
        batch: "fixture".into(),
        base: HEAD.into(),
        run_id: "run-fixture".into(),
        repo_dir: path.into(),
        tool_path: format!("{}:/usr/bin:/bin", path.display()),
        claim_path: path.join("claim.json"),
        ci: path.join("ci"),
        train: path.join("train"),
        adoption: None,
    }
}

#[test]
fn native_batch_provider_exact_attempt_and_idempotent_join() {
    let dir = tempfile::tempdir().unwrap();
    let services = fixture(dir.path());
    let ci = |head| {
        format!("#!/bin/sh\ncat > ci-request\nprintf '%s\\n' '{{\"repo\":\"demo/repo\",\"head\":\"{head}\",\"pr\":7,\"classification\":\"green\",\"run\":13,\"attempt\":2}}'\n")
    };
    write_private_executable(&services.ci, ci("different"));
    assert!(services.ci_class(HEAD, 7).unwrap_err().contains("head"));
    write_private_executable(&services.ci, ci(HEAD));
    let ci = services.ci_class(HEAD, 7).unwrap();
    assert_eq!((ci.run, ci.attempt), (13, 2));
    write_private_executable(&services.train, format!(
        "#!/bin/sh\ncat > train-request\nprintf '%s\\n' \"$PG_IDEMPOTENCY_KEY\" >> train-keys\n         if [ ! -e inclusion ]; then touch inclusion; exit 1; fi\n         printf '%s\\n' '{{\"repo\":\"demo/repo\",\"batch_key\":\"fixture\",\"head\":\"{HEAD}\",\"pr\":7,\"run\":13,\"attempt\":2,\"train\":\"t1\",\"manifest\":\"m1\"}}'\n",
    ));
    assert!(services
        .train_join(HEAD, 7, &ci)
        .unwrap_err()
        .contains("exit 1"));
    let join = services.train_join(HEAD, 7, &ci).unwrap();
    assert_eq!((join.train.as_str(), join.manifest.as_str()), ("t1", "m1"));
    let keys = fs::read_to_string(dir.path().join("train-keys")).unwrap();
    let keys: Vec<_> = keys.lines().collect();
    assert_eq!(keys.len(), 2);
    assert_eq!(keys[0], keys[1]);
    let request: Value =
        serde_json::from_slice(&fs::read(dir.path().join("train-request")).unwrap()).unwrap();
    assert_eq!(
        request,
        json!({"repo":"demo/repo","batch_key":"fixture","head":HEAD,"pr":7,"run":13,"attempt":2})
    );
    assert_eq!(
        fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name() == "inclusion")
            .count(),
        1
    );
}

#[test]
fn native_batch_claim_replays_and_releases_only_acknowledged_epochs() {
    let dir = tempfile::tempdir().unwrap();
    let services = fixture(dir.path());
    write_private_executable(dir.path().join("pg"), format!(
        "#!/bin/sh\n         case \"$1\" in\n         claim-batch) printf '%s\\n' \"$PG_IDEMPOTENCY_KEY\" >> claim-keys; test -e delivered || {{ touch delivered; exit 1; }}; \
         printf '%s\\n' '{{\"results\":[{{\"key\":\"demo:ONE\",\"epoch\":17,\"lease_until\":\"{LEASE}\"}},{{\"key\":\"demo:TWO\",\"error\":\"denied\"}}]}}'; exit 2;;\n         release) printf '%s %s\\n' \"$3\" \"$PG_EPOCH\" >> released; printf '{{}}\\n';;\n         *) exit 99;;\n         esac\n",
    ));
    let items = vec!["demo:ONE".into(), "demo:TWO".into()];
    assert!(services.claim(&items).unwrap_err().contains("unknown"));
    assert!(!dir.path().join("released").exists());
    assert!(services.claim(&items).unwrap_err().contains("refused"));
    assert!(services
        .claim(&items)
        .unwrap_err()
        .contains("previously refused"));
    assert_eq!(
        fs::read_to_string(dir.path().join("released")).unwrap(),
        "demo:ONE 17\n"
    );
    let keys = fs::read_to_string(dir.path().join("claim-keys")).unwrap();
    let keys: Vec<_> = keys.lines().collect();
    assert_eq!(keys.len(), 2);
    assert_eq!(keys[0], keys[1]);
}

#[test]
fn refused_release_falls_back_to_the_keeper_show_verb_without_flags() {
    let dir = tempfile::tempdir().unwrap();
    let services = fixture(dir.path());
    write_private_executable(dir.path().join("pg"), format!(
        "#!/bin/sh\n         case \"$1\" in\n         claim-batch) printf '%s\\n' '{{\"results\":[{{\"key\":\"demo:ONE\",\"epoch\":17,\"lease_until\":\"{LEASE}\"}}]}}'; exit 2;;\n         release) exit 1;;\n         show) test \"$3\" = demo:ONE || exit 98; test \"$4\" = --live && exit 97; printf '%s\\n' '{{\"key\":\"demo:ONE\",\"epoch\":18,\"state\":\"free\"}}';;\n         *) exit 99;;\n         esac\n",
    ));
    let items = vec!["demo:ONE".into()];
    // The epoch already advanced, so `release` refuses; `show` must confirm the release
    // without the `--live` flag the keeper CLI does not have.
    assert!(services.claim(&items).unwrap_err().contains("refused"));
    let claim: Value = serde_json::from_slice(&fs::read(&services.claim_path).unwrap()).unwrap();
    assert_eq!(claim["status"], "refused");
}

#[test]
fn a_saved_held_claim_is_renewed_through_the_keeper_heartbeat() {
    let dir = tempfile::tempdir().unwrap();
    let services = fixture(dir.path());
    write_private_executable(dir.path().join("pg"), format!(
        "#!/bin/sh\n         case \"$1\" in\n         heartbeat-batch) printf '%s\\n' '{{\"results\":[{{\"key\":\"demo:ONE\",\"epoch\":17,\"lease_until\":\"{LEASE}\"}}]}}';;\n         *) exit 99;;\n         esac\n",
    ));
    let grants = vec![Grant {
        key: "demo:ONE".into(),
        epoch: 17,
    }];
    services
        .save_claim(&ClaimRecord::Held {
            grants: grants.clone(),
        })
        .unwrap();
    let items = vec!["demo:ONE".into()];
    let claim = services.claim(&items).unwrap();
    services.renew(&items, &claim).unwrap();
    let other = Claim {
        claim: "0".repeat(64),
    };
    assert!(services.renew(&items, &other).is_err());
}

/// A CI wait applies only to the PR and head requested by this writer.
#[test]
fn native_batch_pending_ci_preserves_the_exact_head() {
    let dir = tempfile::tempdir().unwrap();
    let services = fixture(dir.path());
    let pending = |head| {
        format!("#!/bin/sh\nprintf '%s\\n' '{{\"repo\":\"demo/repo\",\"head\":\"{head}\",\"pr\":7,\"status\":\"queued\"}}'\n")
    };
    write_private_executable(&services.ci, pending(HEAD));
    assert!(services
        .ci_class(HEAD, 7)
        .unwrap_err()
        .starts_with("ci_pending:"));
    write_private_executable(&services.ci, pending("different"));
    assert!(services.ci_class(HEAD, 7).unwrap_err().contains("head"));
}
