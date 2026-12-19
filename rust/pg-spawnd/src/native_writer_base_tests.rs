use super::*;

fn git_in(dir: &Path, args: &[&str]) -> String {
    output(
        Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
            ])
            .args(args),
    )
    .unwrap()
}

/// A host over a clone whose `origin` has only `main`; `lane/local` exists in the clone alone.
fn local_base_fixture(dir: &Path) -> Host {
    let origin = dir.join("origin.git");
    let repo = dir.join("repo");
    git_in(dir, &["init", "-q", "--bare", "-b", "main", "origin.git"]);
    git_in(
        dir,
        &[
            "clone",
            "-q",
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            origin.to_str().unwrap(),
            "repo",
        ],
    );
    // The fixture's file content is compared byte for byte: no host setting may change line endings.
    git_in(&repo, &["config", "core.autocrlf", "false"]);
    git_in(&repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
    git_in(&repo, &["push", "-q", "origin", "HEAD:refs/heads/main"]);
    git_in(&repo, &["checkout", "-q", "-b", "lane/local"]);
    git_in(
        &repo,
        &["commit", "-q", "--allow-empty", "-m", "unpushed lane head"],
    );
    Host {
        cargo_slot: Default::default(),
        fixture_build: Default::default(),
        lab: Default::default(),
        repo,
        run_id: "run-local-base".into(),
        cwd: dir.join("worktrees/run-local-base"),
        reviews: dir.join("reviews"),
        record_path: dir.join("record.json"),
        base_ref: "refs/heads/lane/local".into(),
        merge_other: None,
        tool_path: std::env::var("PATH").unwrap(),
        effort: WRITER_EFFORT.into(),
        state: dir.to_path_buf(),
        brief: "brief".into(),
        push_ref: Some("refs/heads/phase/local-result".into()),
        fast_checks_stand_in: super::review_tests::stand_in_argv(),
        reviews_started: 0,
        review_override: None,
        review_cli: vec!["false".into()],
        python_src: None,
    }
}

#[cfg(unix)]
#[test]
/// A live turn below its stop floor is terminated and its limiting sample is recorded.
fn host_reaps_a_writer_when_disk_crosses_the_stop_floor() {
    const FIXTURE: &str = "PG_NATIVE_DISK_FLOOR_FIXTURE";
    let Some(root) = std::env::var_os(FIXTURE) else {
        let root = tempfile::tempdir().unwrap();
        let name = std::thread::current();
        let mut child = Command::new(std::env::current_exe().unwrap());
        pg_worker_core::git_test_support::configure(&mut child, root.path());
        // The real launch takes a cargo lease. A cache trim of the caller's target must
        // not stop the fixture before it reaches the mocked disk probe.
        let result = child
            .args(["--exact", name.name().unwrap(), "--nocapture"])
            .env(FIXTURE, root.path())
            .env(
                "PLANGRAPH_CARGO_TARGET_DIR",
                root.path().join("cargo-target"),
            )
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&result.stdout);
        assert!(
            result.status.success() && stdout.contains("1 passed; 0 failed"),
            "stdout:\n{stdout}\nstderr:\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        return;
    };
    let dir = tempfile::tempdir_in(root).unwrap();
    let mut host = local_base_fixture(dir.path());
    host.cwd = host.repo.clone();
    let run = host.state.join("runs").join(&host.run_id);
    fs::create_dir_all(&run).unwrap();
    host.record_path = run.join("record.json");
    pg_worker_core::executable_test_support::write_private_executable(
        dir.path().join("codex"),
        "#!/bin/sh\necho $$ > writer.pid\nexec sleep 600\n",
    );
    let path = std::env::var_os("PATH").unwrap();
    host.tool_path = std::env::join_paths(
        std::iter::once(dir.path().to_path_buf()).chain(std::env::split_paths(&path)),
    )
    .unwrap()
    .into_string()
    .unwrap();

    let refusal = session::execute_with_disk_guard(
        &host,
        None,
        "brief",
        || {
            if !host.cwd.join("writer.pid").is_file() {
                return Ok(());
            }
            DiskSample {
                path: host.cwd.clone(),
                bytes: 0,
            }
            .require(2)
        },
        |_, _, _| Ok(()),
    )
    .unwrap_err();
    assert_eq!(
        refusal,
        format!(
            "disk_low: need 2 GiB free at {}; available_bytes=0",
            host.cwd.display()
        )
    );
    let pid = fs::read_to_string(host.cwd.join("writer.pid")).unwrap();
    let pid: i32 = pid.trim().parse().unwrap();
    assert_ne!(unsafe { libc::kill(pid, 0) }, 0, "writer was not reaped");
}

#[test]
fn commit_range_counts_a_cherry_pick_and_excludes_base_history() {
    let dir = tempfile::tempdir().unwrap();
    let mut host = local_base_fixture(dir.path());
    host.cwd = host.repo.clone();
    let main = git_in(&host.cwd, &["rev-parse", "main"]);
    let base = git_in(&host.cwd, &["rev-parse", "HEAD"]);
    git_in(&host.cwd, &["checkout", "-qb", "old-lane", &main]);
    git_in(&host.cwd, &["commit", "-qm", "work", "--allow-empty"]);
    let original = git_in(&host.cwd, &["rev-parse", "HEAD"]);
    git_in(&host.cwd, &["checkout", "-q", "lane/local"]);
    git_in(&host.cwd, &["cherry-pick", "--allow-empty", &original]);
    let picked = git_in(&host.cwd, &["rev-parse", "HEAD"]);

    assert_ne!(original, picked);
    assert!(host.has_commits_beyond(&base, &picked).unwrap());
    assert!(!host.has_commits_beyond(&base, &base).unwrap());
    assert!(!host.has_commits_beyond(&base, &main).unwrap());
}

#[test]
fn base_ref_that_exists_only_in_the_host_repo_starts_and_pushes_its_result() {
    let dir = tempfile::tempdir().unwrap();
    let mut host = local_base_fixture(dir.path());
    let local_head = git_in(&host.repo, &["rev-parse", "refs/heads/lane/local"]);
    assert_eq!(host.prepare().unwrap(), local_head);
    assert_eq!(git_in(&host.cwd, &["rev-parse", "HEAD"]), local_head);
    git_in(
        &host.cwd,
        &["commit", "-q", "--allow-empty", "-m", "writer result"],
    );
    let head = git_in(&host.cwd, &["rev-parse", "HEAD"]);
    assert_eq!(
        host.push_at_quota(&head).unwrap().as_deref(),
        Some("refs/heads/phase/local-result")
    );
    let origin = dir.path().join("origin.git");
    assert_eq!(
        git_in(&origin, &["rev-parse", "refs/heads/phase/local-result"]),
        head
    );
    let saved = commands::read_record(&host.record_path).unwrap();
    assert_eq!(saved["push_publication"]["authority"]["quota_stop"], true);
    assert_eq!(saved["push_publication"]["pending"]["entered_git"], true);
    assert!(saved["push_publication"]["pending"]["stamp"]
        .as_str()
        .unwrap()
        .is_empty());
    fs::write(host.cwd.join("tracked"), "staged fixture").unwrap();
    git_in(&host.cwd, &["add", "tracked"]);
    let refusal = host.push_at_quota(&head).unwrap_err();
    assert!(
        refusal.contains("HEAD or tracked files changed"),
        "{refusal}"
    );
}

#[cfg(unix)]
#[path = "native_writer_base_push_tests.rs"]
mod push_tests;
#[cfg(unix)]
pub(crate) use push_tests::check_host_publication_retry;

#[test]
fn batch_fix_merge_card_starts_conflicting_merge_from_an_older_base() {
    const FIXTURE: &str = "PG_MERGE_CARD_FIXTURE";
    let Some(root) = std::env::var_os(FIXTURE) else {
        let root = tempfile::tempdir().unwrap();
        let mut command = Command::new(std::env::current_exe().unwrap());
        pg_worker_core::git_test_support::configure(&mut command, root.path());
        let output = command
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--nocapture",
            ])
            .env(FIXTURE, root.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    };

    let mut host = local_base_fixture(Path::new(&root));
    let path = host.repo.join("conflict.txt");
    fs::write(&path, "writer side\n").unwrap();
    git_in(&host.repo, &["add", "conflict.txt"]);
    git_in(&host.repo, &["commit", "-qm", "writer side"]);
    let base = git_in(&host.repo, &["rev-parse", "HEAD"]);
    git_in(&host.repo, &["checkout", "--detach", "origin/main"]);
    fs::write(&path, "upstream side\n").unwrap();
    git_in(&host.repo, &["add", "conflict.txt"]);
    git_in(&host.repo, &["commit", "-qm", "upstream side"]);
    git_in(&host.repo, &["push", "origin", "HEAD:refs/heads/main"]);
    let other = git_in(&host.repo, &["rev-parse", "HEAD"]);
    host.configure(&json!({"prompt":"Resolve this merge", "card":{"merge":{
        "base":"refs/heads/lane/local","other":"refs/heads/main"
    }}}))
    .unwrap();
    assert_eq!(host.prepare().unwrap(), base);
    assert_eq!(git_in(&host.cwd, &["rev-parse", "HEAD"]), base);
    assert_eq!(git_in(&host.cwd, &["rev-parse", "MERGE_HEAD"]), other);
    assert_eq!(
        git_in(&host.cwd, &["diff", "--name-only", "--diff-filter=U"]),
        "conflict.txt"
    );
    fs::write(host.cwd.join("conflict.txt"), "resolution\n").unwrap();
    git_in(&host.cwd, &["add", "conflict.txt"]);
    git_in(&host.cwd, &["commit", "-qm", "resolve merge"]);
    assert_eq!(git_in(&host.cwd, &["rev-parse", "HEAD^2"]), other);
    let head = git_in(&host.cwd, &["rev-parse", "HEAD"]);
    host.require_merge_resolution(&head).unwrap();
    assert_eq!(git_in(&host.repo, &["cat-file", "-t", &head]), "commit");
}

#[test]
fn base_ref_on_neither_remote_nor_host_repo_is_refused_by_name_before_a_worktree() {
    let dir = tempfile::tempdir().unwrap();
    let mut host = local_base_fixture(dir.path());
    host.base_ref = "refs/heads/lane/missing".into();
    let error = host.prepare().unwrap_err();
    assert!(error.contains("refs/heads/lane/missing"), "{error}");
    assert!(!host.cwd.exists());
}

#[test]
fn a_different_ref_that_only_contains_the_name_is_never_the_base() {
    let dir = tempfile::tempdir().unwrap();
    let mut host = local_base_fixture(dir.path());
    // Local `refs/heads/refs/heads/missing` would answer `rev-parse refs/heads/missing`.
    git_in(
        &host.repo,
        &[
            "update-ref",
            "refs/heads/refs/heads/missing",
            "refs/heads/lane/local",
        ],
    );
    host.base_ref = "refs/heads/missing".into();
    let error = host.prepare().unwrap_err();
    assert!(error.contains("refs/heads/missing"), "{error}");
    assert!(!host.cwd.exists());
}

#[test]
fn a_longer_remote_ref_does_not_hide_the_host_local_base() {
    let dir = tempfile::tempdir().unwrap();
    let mut host = local_base_fixture(dir.path());
    // `ls-remote origin refs/heads/lane/local` also lists `refs/heads/other/refs/heads/lane/local`.
    git_in(
        &host.repo,
        &[
            "push",
            "-q",
            "origin",
            "refs/heads/main:refs/heads/other/refs/heads/lane/local",
        ],
    );
    let local_head = git_in(&host.repo, &["rev-parse", "refs/heads/lane/local"]);
    assert_eq!(host.prepare().unwrap(), local_head);
}

#[test]
fn a_base_ref_ending_in_a_unicode_space_is_matched_byte_for_byte() {
    let dir = tempfile::tempdir().unwrap();
    let mut host = local_base_fixture(dir.path());
    let name = "refs/heads/lane/nbsp\u{a0}";
    git_in(&host.repo, &["update-ref", name, "refs/heads/lane/local"]);
    host.base_ref = name.into();
    let local_head = git_in(&host.repo, &["rev-parse", "refs/heads/lane/local"]);
    assert_eq!(host.prepare().unwrap(), local_head);
}

#[test]
fn native_creation_waits_for_the_reaper_lock() {
    let dir = tempfile::tempdir().unwrap();
    let mut host = local_base_fixture(dir.path());
    let held = pg_worker_core::worktree::mutation_lock(&host.repo).unwrap();
    let error = host.prepare().unwrap_err();
    assert!(
        error.contains("lock not acquired before the deadline"),
        "{error}"
    );
    assert!(!host.cwd.exists());
    drop(held);
    host.prepare().unwrap();
    assert!(host.cwd.exists());
}

#[test]
fn native_review_base_gate_binds_the_writer_record_to_one_head() {
    let dir = tempfile::tempdir().unwrap();
    let mut host = local_base_fixture(dir.path());
    host.base_ref = "refs/heads/main".into();
    let base = host.prepare().unwrap();
    git_in(
        &host.cwd,
        &["commit", "-qm", "writer result", "--allow-empty"],
    );
    let head = git_in(&host.cwd, &["rev-parse", "HEAD"]);
    git_in(&host.repo, &["checkout", "-q", "main"]);
    git_in(&host.repo, &["commit", "-qm", "train", "--allow-empty"]);
    git_in(&host.repo, &["push", "-q", "origin", "main"]);
    let main = git_in(&host.repo, &["rev-parse", "HEAD"]);

    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../src");
    let output = crate::test_python::command()
        .env("PYTHONPATH", src)
        .args(["-c", r#"
import asyncio, sys
from types import SimpleNamespace
from plangraph.spawner.base_fresh import admit_base

repo, base, head, main = sys.argv[1:]
writer = dict(run_id='run-fixture', run_kind='native-codex', role='implement', status='running',
              base_admitted=True, repo=repo, base_sha=base, final_head=head,
              fast_checks=dict(head=head, status='passed'),
              review_base=dict(head=head, base=base, main=base, observed_main=main, mode='conflict'))
service = SimpleNamespace(result=lambda _: writer, _save=lambda _: None)
card = dict(review_workspace=True, native_writer_run='run-fixture',
            diff_ref=dict(repo=repo, base=base, head=head))
def check(card, launch=False):
    record = dict(role='review', cwd=repo)
    return asyncio.run(admit_base(service, record, card, launch=launch)), record
for launch in (False, True):
    assert check(dict(card, native_writer_run=None), launch)[1]['reason'] == 'base_stale: behind=1'
    ok, row = check(card, launch)
    assert ok, row
    assert row['base_sha'] == base and row['checked_base_sha'] == head, row
    assert row['review_base'] == writer['review_base'], row
    assert check(dict(card, diff_ref=dict(card['diff_ref'], head=base)), launch)[0] is False
    assert check(dict(card, diff_ref=dict(card['diff_ref'], base=main)), launch)[0] is False
    assert check(dict(card, native_writer_run='run-wrong'), launch)[0] is False
    writer['fast_checks']['status'] = 'failed'
    assert check(card, launch)[0] is False
    writer['fast_checks']['status'] = 'passed'
"#])
        .arg(&host.repo)
        .args([&base, &head, &main])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn review_delta_keeps_accepted_caps_outside_the_destination() {
    let dir = tempfile::tempdir().unwrap();
    let mut host = local_base_fixture(dir.path());
    host.base_ref = "refs/heads/main".into();
    let floor = host.prepare().unwrap();
    let commit = |message| {
        git_in(&host.cwd, &["commit", "-qm", message, "--allow-empty"]);
        git_in(&host.cwd, &["rev-parse", "HEAD"])
    };
    let destination = commit("side destination");
    let cap = commit("accepted cap");
    let previous = commit("head requesting changes");
    let head = commit("fix");
    let record = serde_json::json!({
        "review": {"head":previous, "verdict":"REQUEST_CHANGES"},
        "reviews": [{"head":cap, "verdict":"ACCEPT", "head_acceptance":{"head":cap,
                     "accepted_at":1, "seat_runs":["run-seat"]}}],
    });
    std::fs::create_dir_all(host.record_path.parent().unwrap()).unwrap();
    std::fs::write(&host.record_path, record.to_string()).unwrap();
    for (base, expected_delta) in [(&destination, &destination), (&cap, &previous)] {
        git_in(&host.cwd, &["update-ref", &host.base_pin(), base]);
        let binding = serde_json::to_value(host.prepare_review_base(&head).unwrap()).unwrap();
        assert_eq!(binding["upstream_floor"], floor);
        assert_eq!(binding["base"], base.as_str());
        assert_eq!(binding["diff_base"], expected_delta.as_str());
    }
}

#[path = "native_writer_moving_main_tests.rs"]
mod moving_main;

#[path = "native_writer_ledger_base_tests.rs"]
mod ledger_base;

#[path = "native_writer_rebase_tests.rs"]
mod rebase;

/// Admission reads filesystem counters even when the launch PATH supplies a misleading df.
#[cfg(unix)]
#[test]
fn native_disk_admission_uses_the_host_filesystem_counters() {
    let dir = tempfile::tempdir().unwrap();
    let mut host = local_base_fixture(dir.path());
    host.cwd = host.repo.clone();
    let df = dir.path().join("df");
    pg_worker_core::executable_test_support::write_private_executable(
        &df,
        "#!/bin/sh\n: > \"$3/mock-df-invoked\"\nprintf 'device 100 100 0 100%% /fixture\\n'\n",
    );
    host.tool_path = dir.path().to_str().unwrap().into();

    assert_eq!(host.worktree_free().unwrap().path, host.cwd);
    assert!(!host.cwd.join("mock-df-invoked").exists());
    host.cwd = host.cwd.join("missing/checkout");
    assert_eq!(host.worktree_free().unwrap().path, host.repo);
}

/// Alpha always comes from origin, even when the host has an unpushed branch of the same name.
#[test]
fn native_writer_base_uses_origin_alpha_and_refuses_local_alpha() {
    let temp = tempfile::tempdir().unwrap();
    let mut host = local_base_fixture(temp.path());
    host.base_ref = "refs/heads/alpha".into();
    git_in(&host.repo, &["branch", "alpha", "HEAD"]);
    let pin = host.base_pin();
    assert_eq!(
        host.pin_base(&super::worktree::Admission::new(None), &pin)
            .unwrap_err(),
        "writer base: origin/alpha is unavailable"
    );
    git_in(&host.repo, &["push", "origin", "main:alpha"]);
    host.pin_base(&super::worktree::Admission::new(None), &pin)
        .unwrap();
    assert_eq!(
        git_in(&host.repo, &["rev-parse", &pin]),
        git_in(&host.repo, &["rev-parse", "main"])
    );
}

#[path = "native_writer_origin_tests.rs"]
mod upstream_origin;
