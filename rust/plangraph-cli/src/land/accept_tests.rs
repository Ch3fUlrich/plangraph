use super::accept::{parse, require, AcceptGate, DEFAULT_SINGLE_SEAT, REQUIRED_PAIR};
use super::build_tests::part;
use std::path::Path;

const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const OLD: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

pub(super) fn answer(dir: &Path, name: &str, leg: &str, run: &str, head: &str, verdict: &str) {
    std::fs::write(
        dir.join(name),
        format!(
            "[served by {leg} via spawner run {run}, status completed]\n\nFILES READ: src/lib.rs\nHEAD: {head}\nVERDICT: {verdict}\n"
        ),
    )
    .unwrap();
}

/// Record a counted answer for each fixture part.
pub(super) fn fixture_gate(dir: &Path, parts: &[super::train::PartIn]) -> AcceptGate {
    std::fs::create_dir_all(dir).unwrap();
    for part in parts {
        answer(
            dir,
            &format!("part-{}", part.pr),
            DEFAULT_SINGLE_SEAT,
            &part.receipt.run_id,
            &part.head,
            "ACCEPT",
        );
    }
    AcceptGate::new(dir.to_owned(), DEFAULT_SINGLE_SEAT)
}
#[test]
fn a_part_with_its_last_accept_on_an_older_head_is_refused_naming_part_and_head() {
    let dir = tempfile::tempdir().unwrap();
    let gate = AcceptGate::new(dir.path().to_owned(), DEFAULT_SINGLE_SEAT);
    answer(
        dir.path(),
        "answer",
        DEFAULT_SINGLE_SEAT,
        "run-1",
        OLD,
        "ACCEPT",
    );
    let error = require(&gate, &[part(1, HEAD, None)]).unwrap_err();
    assert!(error.contains("part #1") && error.contains(HEAD), "{error}");
    answer(
        dir.path(),
        "answer",
        DEFAULT_SINGLE_SEAT,
        "run-1",
        HEAD,
        "ACCEPT",
    );
    let lines = require(&gate, &[part(1, HEAD, None)]).unwrap();
    assert_eq!(
        lines,
        [format!("accept #1 head {HEAD} run run-1 file answer")]
    );
}

#[test]
fn a_run_shared_by_an_older_head_request_changes_and_a_new_head_accept_is_refused() {
    for pair in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let gate = AcceptGate::new(dir.path().to_owned(), DEFAULT_SINGLE_SEAT);
        let first = if pair {
            REQUIRED_PAIR[0]
        } else {
            DEFAULT_SINGLE_SEAT
        };
        answer(dir.path(), "first", first, "run-1", HEAD, "ACCEPT");
        if pair {
            answer(
                dir.path(),
                "second",
                REQUIRED_PAIR[1],
                "run-2",
                HEAD,
                "ACCEPT",
            );
        }
        require(&gate, &[part(1, HEAD, None)]).unwrap();
        answer(
            dir.path(),
            "older",
            DEFAULT_SINGLE_SEAT,
            "run-1",
            OLD,
            "REQUEST_CHANGES",
        );
        assert!(require(&gate, &[part(1, HEAD, None)])
            .unwrap_err()
            .contains("run-1"));
        if pair {
            std::fs::remove_file(dir.path().join("older")).unwrap();
            answer(
                dir.path(),
                "older",
                DEFAULT_SINGLE_SEAT,
                "run-2",
                OLD,
                "REQUEST_CHANGES",
            );
            assert!(require(&gate, &[part(1, HEAD, None)]).is_err());
        }
    }
}

#[cfg(unix)]
#[test]
fn an_unreadable_answer_refuses_the_gate() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let dir = tempfile::tempdir().unwrap();
    let gate = AcceptGate::new(dir.path().to_owned(), DEFAULT_SINGLE_SEAT);
    answer(
        dir.path(),
        "first",
        DEFAULT_SINGLE_SEAT,
        "run-1",
        HEAD,
        "ACCEPT",
    );
    let unreadable = dir.path().join("bad");
    std::fs::write(&unreadable, "cannot inspect").unwrap();
    std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o000)).unwrap();
    assert!(require(&gate, &[part(1, HEAD, None)])
        .unwrap_err()
        .contains("bad"));
    std::fs::remove_file(&unreadable).unwrap();
    symlink(dir.path().join("missing"), &unreadable).unwrap();
    assert!(require(&gate, &[part(1, HEAD, None)])
        .unwrap_err()
        .contains("bad"));
}

#[test]
fn repeated_headers_conflicting_heads_and_conflicting_verdicts_do_not_count() {
    let header =
        format!("[served by {DEFAULT_SINGLE_SEAT} via spawner run run-1, status completed]");
    let fields = format!("FILES READ: x\nHEAD: {HEAD}\nVERDICT: ACCEPT\n");
    assert!(parse(&format!("{header}\n{fields}")).is_some());
    for ambiguous in [
        format!("{header}\n{header}\n{fields}"),
        format!("{header}\nHEAD: {OLD}\n{fields}"),
        format!("{header}\nVERDICT: REQUEST_CHANGES\n{fields}"),
    ] {
        assert!(parse(&ambiguous).is_none(), "{ambiguous}");
    }
}

#[test]
fn the_required_pair_is_muse_and_subq_with_deepseek_for_a_capped_subq() {
    for (second, counts) in [
        ("opencode-go-subq-savant", true),
        ("opencode-go-deepseek-v4-flash", true),
        ("opencode-go-glm-5.3-flash", false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let gate = AcceptGate::new(dir.path().to_owned(), DEFAULT_SINGLE_SEAT);
        answer(
            dir.path(),
            "first",
            REQUIRED_PAIR[0],
            "run-1",
            HEAD,
            "ACCEPT",
        );
        answer(dir.path(), "second", second, "run-2", HEAD, "ACCEPT");
        let result = require(&gate, &[part(1, HEAD, None)]);
        assert_eq!(result.is_ok(), counts, "{second}: {result:?}");
    }
}

#[test]
fn a_historical_answer_is_reported_only_when_the_current_policy_no_longer_counts_it() {
    use super::accept::uncounted_heads;

    let dir = tempfile::tempdir().unwrap();
    answer(
        dir.path(),
        "historic",
        "retired-seat",
        "run-1",
        HEAD,
        "ACCEPT",
    );
    let gate = AcceptGate::new(dir.path().to_owned(), DEFAULT_SINGLE_SEAT);
    let receipts = || {
        [
            (HEAD.into(), vec!["run-1".into()]),
            (OLD.into(), vec!["run-missing".into()]),
        ]
        .into_iter()
    };
    assert_eq!(
        uncounted_heads(&gate, receipts()).unwrap(),
        std::collections::BTreeSet::from([HEAD.into()])
    );
    answer(
        dir.path(),
        "fresh",
        DEFAULT_SINGLE_SEAT,
        "run-2",
        HEAD,
        "ACCEPT",
    );
    assert!(uncounted_heads(&gate, receipts()).unwrap().is_empty());
}
