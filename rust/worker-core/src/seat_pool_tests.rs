use super::*;
use crate::writer_cleanup::{save_lifecycle, tests::Fixture};

fn grant(f: &Fixture, run: &str) {
    slots::with_table(&f.state, Duration::from_secs(5), |t| {
        t.active.push(crate::slots::ActiveSlot {
            run_id: run.into(),
            pid: 1,
            start_time: 1,
            role: crate::hosts::Role::Review,
            class: SlotClass::Seat,
            repo_id: "fixture".into(),
            seat_slot: Some(1),
            group: Some("fixture".into()),
            reservation_mb: 0,
            created_ms: 0,
            bound: true,
        });
    })
    .unwrap();
}
fn checkout_head(path: &Path) -> String {
    String::from_utf8(git(path, &["rev-parse", "HEAD"]).unwrap())
        .unwrap()
        .trim()
        .to_owned()
}
fn workspace(f: &Fixture) -> Workspace {
    let sha = checkout_head(Path::new(&f.repo.root));
    Workspace {
        repo_id: "fixture".into(),
        mode: Mode::Seat,
        base_sha: Some(sha.clone()),
        revision_sha: Some(sha),
        branch: None,
    }
}
pub(crate) fn seat(f: &mut Fixture) -> SeatProof {
    grant(f, "run");
    let proof = prepare_seat(&f.repo, &workspace(f), &f.state, "run", 1).unwrap();
    f.record.checkout = proof.checkout.clone();
    save_lifecycle(&f.state, &f.record).unwrap();
    proof
}
#[test]
fn granted_slot_rejects_option_ref_path() {
    let f = Fixture::new();
    grant(&f, "run");
    for sha in [
        "--recurse-submodules=on",
        "HEAD",
        "../HEAD",
        &"A".repeat(40),
    ] {
        let mut ws = workspace(&f);
        ws.revision_sha = Some(sha.into());
        assert!(matches!(
            prepare_seat(&f.repo, &ws, &f.state, "run", 1),
            Err(WriterError::Invalid)
        ));
    }
    assert!(!Path::new(&f.repo.worktrees_root).join("seat-01").exists());
}
#[test]
fn concurrent_grants_cannot_share_seat() {
    let f = Fixture::new();
    std::thread::scope(|s| {
        let a = s.spawn(|| grant(&f, "run"));
        let b = s.spawn(|| grant(&f, "other"));
        a.join().unwrap();
        b.join().unwrap();
    });
    for run in ["run", "other"] {
        assert!(prepare_seat(&f.repo, &workspace(&f), &f.state, run, 1).is_err());
    }
}
#[test]
fn detached_reset_cleans_ignored_and_untracked() {
    let mut f = Fixture::new();
    let p = seat(&mut f);
    fs::write(p.checkout.join(".gitignore"), "ignored\n").unwrap();
    fs::write(p.checkout.join("ignored"), "secret").unwrap();
    fs::write(p.checkout.join("untracked"), "scratch").unwrap();
    let p = prepare_seat(&f.repo, &workspace(&f), &f.state, "run", 1).unwrap();
    for name in [".gitignore", "ignored", "untracked"] {
        assert!(!p.checkout.join(name).exists());
    }
    assert!(git(&p.checkout, &["symbolic-ref", "HEAD"]).is_err());
}
#[test]
fn head_porcelain_before_after() {
    let mut f = Fixture::new();
    let p = seat(&mut f);
    assert_eq!(
        git(&p.checkout, &["rev-parse", "HEAD"]).unwrap(),
        format!("{}\n", p.head_at_start).as_bytes()
    );
    assert!(git(&p.checkout, &["status", "--porcelain=v1", "-z"])
        .unwrap()
        .is_empty());
    let record = finish_seat(&f.repo, &p).unwrap();
    assert_eq!(record.head_at_start, record.head_at_end);
    git(
        &p.checkout,
        &["symbolic-ref", "HEAD", "refs/heads/attached"],
    )
    .unwrap();
    assert!(finish_seat(&f.repo, &p).is_err());
    assert!(finish_seat(&f.repo, &p).is_ok());
}

fn commit_empty(path: &Path) -> String {
    // Use isolated plumbing to move HEAD without changing the checkout contents.
    let run = |args: &[&str]| {
        let out = crate::git_test_support::command(path)
            .args(["-c", "core.hooksPath="])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    let tree = run(&["rev-parse", "HEAD^{tree}"]);
    let sha = run(&["commit-tree", &tree, "-p", "HEAD", "-m", "advance"]);
    run(&["update-ref", "HEAD", &sha]);
    sha
}

#[test]
fn seat_is_pinned_to_the_requested_head_when_repository_head_differs() {
    let mut f = Fixture::new();
    let ws = workspace(&f);
    let root = Path::new(&f.repo.root);
    let repository_head = commit_empty(root);
    let requested = ws.revision_sha.as_deref().unwrap();
    assert_eq!(checkout_head(root), repository_head);
    assert_ne!(requested, repository_head);

    grant(&f, "run");
    let proof = prepare_seat(&f.repo, &ws, &f.state, "run", 1).unwrap();
    assert_eq!(proof.head_at_start, requested);
    assert_eq!(checkout_head(&proof.checkout), requested);
    f.record.checkout = proof.checkout.clone();
    save_lifecycle(&f.state, &f.record).unwrap();
    let record = finish_seat(&f.repo, &proof).unwrap();
    assert_eq!(record.head_at_start, requested);
    assert_eq!(record.head_at_end, requested);
}

#[test]
fn clean_verifier_returns_measured_checkout_head() {
    let mut f = Fixture::new();
    let proof = seat(&mut f);
    // The verifier must return the observed OID so finish_seat can record it.
    let measured: String = clean(&f.repo, &proof.checkout, &proof.head_at_start).unwrap();
    assert_eq!(measured, checkout_head(&proof.checkout));
}

#[test]
fn dirty_slot_is_clean_and_repinned_on_next_grant() {
    let mut f = Fixture::new();
    let first = seat(&mut f);
    let leftover = first.checkout.join("leftover");
    fs::write(&leftover, "scratch").unwrap();
    let next_head = commit_empty(Path::new(&f.repo.root));
    assert_ne!(first.head_at_start, next_head);
    assert!(slots::with_table(&f.state, Duration::from_secs(5), |t| {
        slots::release(t, &first.run_id, 1, 1)
    })
    .unwrap());

    grant(&f, "next-run");
    let reused = prepare_seat(&f.repo, &workspace(&f), &f.state, "next-run", 1).unwrap();
    assert_eq!(reused.checkout, first.checkout);
    assert_eq!(reused.head_at_start, next_head);
    assert_eq!(checkout_head(&reused.checkout), next_head);
    assert!(!leftover.exists());
    assert!(git(&reused.checkout, &["status", "--porcelain=v1", "-z"])
        .unwrap()
        .is_empty());
    assert!(git(&reused.checkout, &["symbolic-ref", "-q", "HEAD"]).is_err());
}

#[test]
fn late_finish_preserves_the_released_slot_at_the_new_head() {
    let mut f = Fixture::new();
    let first = seat(&mut f);
    fs::write(first.checkout.join("leftover"), "scratch").unwrap();
    let next_head = commit_empty(Path::new(&f.repo.root));
    assert!(
        slots::with_table(&f.state, Duration::from_secs(5), |table| {
            slots::release(table, &first.run_id, 1, 1)
        })
        .unwrap()
    );

    grant(&f, "next-run");
    let next = prepare_seat(&f.repo, &workspace(&f), &f.state, "next-run", 1).unwrap();
    assert_eq!(next.checkout, first.checkout);
    assert!(matches!(
        finish_seat(&f.repo, &first),
        Err(WriterError::Verify)
    ));
    assert_eq!(checkout_head(&next.checkout), next_head);
    assert!(git(&next.checkout, &["status", "--porcelain=v1", "-z"])
        .unwrap()
        .is_empty());
}

#[test]
fn moved_detached_head_fails_and_resets() {
    let mut f = Fixture::new();
    let proof = seat(&mut f);
    let moved = commit_empty(&proof.checkout);
    assert_ne!(moved, proof.head_at_start);
    assert_eq!(checkout_head(&proof.checkout), moved);
    assert!(git(&proof.checkout, &["symbolic-ref", "-q", "HEAD"]).is_err());
    assert!(git(&proof.checkout, &["status", "--porcelain=v1", "-z"])
        .unwrap()
        .is_empty());

    assert!(matches!(
        finish_seat(&f.repo, &proof),
        Err(WriterError::Verify)
    ));
    assert_eq!(checkout_head(&proof.checkout), proof.head_at_start);
    assert!(finish_seat(&f.repo, &proof).is_ok());
}

#[test]
fn dirty_slot_fails_and_resets() {
    let mut f = Fixture::new();
    let p = seat(&mut f);
    fs::write(p.checkout.join("dirty"), "scratch").unwrap();
    assert!(finish_seat(&f.repo, &p).is_err());
    assert!(!p.checkout.join("dirty").exists());
    assert!(finish_seat(&f.repo, &p).is_ok());
}
#[test]
fn caches_outside_survive_reset() {
    let mut f = Fixture::new();
    let cache = f.state.join("cache");
    fs::write(&cache, "keep").unwrap();
    let p = seat(&mut f);
    fs::write(p.checkout.join("dirty"), "scratch").unwrap();
    assert!(finish_seat(&f.repo, &p).is_err());
    assert_eq!(fs::read(cache).unwrap(), b"keep");
}
#[test]
fn rejects_injection_and_missing_grants() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = RepoEntry {
        live_dir: None,
        health_checks: None,
        root: tmp.path().to_string_lossy().into(),
        worktrees_root: tmp.path().to_string_lossy().into(),
        remote: "unused".into(),
        python: None,
        import_roots: vec![],
        cache_env: Default::default(),
    };
    let mut ws = Workspace {
        repo_id: "fixture".into(),
        mode: Mode::Read,
        base_sha: None,
        revision_sha: Some("a".repeat(40)),
        branch: None,
    };
    assert!(prepare_seat(&repo, &ws, tmp.path(), "run", 1).is_err());
    assert!(prepare_seat(&repo, &ws, tmp.path(), "../run", 1).is_err());
    ws.revision_sha = Some("--all".into());
    assert!(prepare_seat(&repo, &ws, tmp.path(), "run", 1).is_err());
}

#[test]
fn cache_reset_fixture_does_not_invoke_commit_signing() {
    let f = Fixture::with_config(&[
        ("commit.gpgsign", "true"),
        ("gpg.program", "plangraph-no-such-signing-program"),
    ]);
    assert!(!git(Path::new(&f.repo.root), &["rev-parse", "HEAD"])
        .unwrap()
        .is_empty());
}

#[test]
fn caches_outside_survive_reset_stress() {
    for _ in 0..50 {
        caches_outside_survive_reset();
    }
}

#[test]
fn seat_creation_waits_for_the_reaper_lock() {
    let f = Fixture::new();
    let root = Path::new(&f.repo.root);
    let dir = tempfile::tempdir().unwrap();
    let tree = dir.path().join("seat");
    let sha = workspace(&f).revision_sha.unwrap();
    let held = crate::worktree::mutation_lock(root).unwrap();
    std::thread::scope(|scope| {
        let (start, started) = std::sync::mpsc::channel();
        let (finish, finished) = std::sync::mpsc::channel();
        let (repo, dest) = (&f.repo, &tree);
        let worker = scope.spawn(move || {
            start.send(()).unwrap();
            finish.send(create(repo, dest, &sha)).unwrap();
        });
        started.recv().unwrap();
        let before_release = finished.recv_timeout(Duration::from_secs(1));
        let registered = tree.exists();
        drop(held);
        worker.join().unwrap();
        assert!(matches!(
            before_release,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        ));
        assert!(!registered);
        finished.recv().unwrap().unwrap();
        assert!(tree.exists());
    });
}
