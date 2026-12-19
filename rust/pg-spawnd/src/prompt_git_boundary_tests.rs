use super::*;
use std::cell::Cell;

#[test]
fn non_joint_inline_refuses_binary_evidence() {
    assert_inline_review_refused(b"\0binary payload", "binary patch");
}

/// Writer exclusions use the same pinned objects as the patch.
#[test]
fn review_regression_pinned_writers_ignore_replacement_commits() {
    let (root, repo, diff) = fixture();
    git(
        &root,
        &[
            "commit",
            "--allow-empty",
            "-qm",
            "pinned\n\nWriter: original-model fixture",
        ],
    );
    let pinned = git(&root, &["rev-parse", "HEAD"]);
    git(
        &root,
        &[
            "commit",
            "--allow-empty",
            "-qm",
            "alternate\n\nWriter: alternate-model fixture",
        ],
    );
    let alternate = git(&root, &["rev-parse", "HEAD"]);
    git(&root, &["replace", &pinned, &alternate]);

    let writers = head_writers_with(
        &repo,
        &DiffRef {
            head_sha: pinned,
            ..diff
        },
        Duration::from_secs(10),
        Instant::now,
        |_, _, _, _| Ok(()),
    );
    std::fs::remove_dir_all(root).unwrap();
    assert_eq!(writers.unwrap(), ["original-model"]);
}

#[test]
fn non_joint_inline_refuses_oversized_evidence() {
    assert_inline_review_refused(&b"large payload\n".repeat(1000), "prompt_too_large");
}

/// Run registered inline preparation against a patch that cannot be delivered intact.
fn assert_inline_review_refused(contents: &[u8], reason: &str) {
    let (root, mut launch, mut args, repos) = review_fixture();
    let leg = serde_json::json!({"tool_mode":"inline-only", "max_request_tokens":1000});
    std::fs::write(root.join("changed"), contents).unwrap();
    git(&root, &["add", "changed"]);
    git(&root, &["commit", "-qm", "change"]);
    args["card"]["diff_ref"]["head_sha"] = git(&root, &["rev-parse", "HEAD"]).into();
    args["card"]["diff_ref"]["paths"] = serde_json::json!(["changed"]);
    let result = crate::prompt::prepare_review(&args, &leg, &mut launch, &repos, true);
    std::fs::remove_dir_all(root).unwrap();
    let error = result.expect_err("inline-only review requires the complete patch");
    assert!(error.to_string().contains(reason), "{error}");
    assert_eq!(launch.stdin.as_deref(), Some("context"));
}

#[test]
fn batch_fix_joint_review_preserves_requested_paths() {
    let (root, _launch, args, _) = review_fixture();
    let base = args["card"]["diff_ref"]["base_sha"].as_str().unwrap();
    std::fs::write(root.join("selected"), b"\0binary evidence").unwrap();
    std::fs::write(root.join("excluded"), b"excluded change").unwrap();
    git(&root, &["add", "selected", "excluded"]);
    git(&root, &["commit", "-qm", "scoped changes"]);
    let head = git(&root, &["rev-parse", "HEAD"]);
    let args = serde_json::json!({"prompt":"Review the requested path","card":{"diff_ref":{
        "repo":root,"base":base,"head":head,"paths":["selected"]
    }}});
    let plan = crate::review_part_scope::joint_plan(
        args.as_object().unwrap(),
        &[serde_json::json!({"tool_mode":"tools"})],
    )
    .unwrap_or_else(|error| panic!("{}", error.into_error_data().message));
    let parts = &plan.plan.manifest.parts;
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0].paths, ["selected"]);
    assert_eq!(parts[1].name.as_deref(), Some("integration"));
    assert_eq!(parts[1].paths, ["selected"]);
    std::fs::remove_dir_all(root).unwrap();
}

/// Ordinary repository seats can use CLI validation while split seats need a resolvable range.
#[test]
fn batch_fix_repository_tool_review_does_not_require_patch_planning() {
    let (root, launch, fixture, _) = review_fixture();
    let mut args = serde_json::json!({"role":"review", "card":{"diff_ref":{
        "repo":root,"base":"missing-base","head":"HEAD"
    }}});
    let leg = serde_json::json!({
        "harness":"agy","model":"gemini-4-hydrogen-high","tool_mode":"tools",
        "review_limits":{"max_changed_lines":1}
    });
    let plan = |args: &serde_json::Value| {
        crate::review_part_scope::plan(args.as_object().unwrap(), &leg, &launch)
    };
    assert!(matches!(plan(&args), Ok(None)));
    args["card"]["review_parts"] = true.into();
    assert!(plan(&args).is_err());
    args["card"]["review_parts"] = false.into();
    args["card"]["diff_ref"]["base"] = fixture["card"]["diff_ref"]["base_sha"].clone();
    let result = plan(&args).unwrap_or_else(|error| panic!("{}", error.into_error_data().message));
    std::fs::remove_dir_all(root).unwrap();
    assert!(result.unwrap().plan.manifest.parts.len() > 1);
}

#[test]
fn batch_fix_scoped_attachment_uses_the_prepared_request_budget() {
    use crate::review_part_scope::{attach, PartDispatch};
    use pg_worker_core::review_split::{ReviewManifest, ReviewPart};
    let (root, mut launch, _, _) = review_fixture();
    launch.max_request_tokens = Some(100);
    let manifest = ReviewManifest {
        criteria_digest: String::new(),
        base: "base".into(),
        head: "head".into(),
        parts: vec![ReviewPart {
            name: None,
            dependency_digest: String::new(),
            paths: vec!["file".into()],
            hunks: vec![],
            changed_lines: 1,
            file_count: 1,
            digest: "fixture".into(),
        }],
    };
    let digest = manifest.digest();
    let part = PartDispatch {
        group: "fixture",
        manifest: &manifest,
        digest: &digest,
        index: 0,
        bytes: &[b'x'; 301],
        inline: true,
    };
    let leg = serde_json::json!({"tool_mode":"inline-only","max_request_tokens":500});
    let error = attach(&part, &mut launch, &leg, "run-fixture", true).unwrap_err();
    std::fs::remove_dir_all(root).unwrap();
    assert!(error
        .into_error_data()
        .message
        .contains("scoped inline patch exceeds byte limit"));
}

#[test]
fn split_inline_refuses_binary_file_summaries() {
    let (root, mut launch, args, _) = review_fixture();
    let base = args["card"]["diff_ref"]["base_sha"].as_str().unwrap();
    std::fs::write(root.join("binary"), b"\0payload").unwrap();
    git(&root, &["add", "binary"]);
    git(&root, &["commit", "-qm", "binary"]);
    let head = git(&root, &["rev-parse", "HEAD"]);
    let args = serde_json::json!({"card":{"diff_ref":{"repo":root,"base":base,"head":head}}});
    launch.split_inline_diff = true;
    let leg = serde_json::json!({"tool_mode":"inline-only"});
    let result = crate::review_part_scope::plan(args.as_object().unwrap(), &leg, &launch);
    std::fs::remove_dir_all(root).unwrap();
    let error = result
        .err()
        .expect("a binary summary cannot serve as inline evidence");
    assert!(error
        .into_error_data()
        .message
        .contains("requires repository tools"));
}

#[test]
fn inline_diff_sizes_the_exact_selected_git_paths() {
    let (root, repo, unscoped) = fixture();
    std::fs::create_dir(root.join("sub")).unwrap();
    std::fs::write(root.join("sub/selection"), b"selected line\n").unwrap();
    git(&root, &["add", "sub/selection"]);
    git(&root, &["commit", "-qm", "selected change"]);
    let unscoped = DiffRef {
        head_sha: git(&root, &["rev-parse", "HEAD"]),
        ..unscoped
    };
    let scoped = DiffRef {
        paths: Some(vec!["sub".into()]),
        ..unscoped.clone()
    };
    let expected = |paths: &[&str]| {
        let output = isolated_git(&root)
            .args([
                "--literal-pathspecs",
                "diff",
                &unscoped.base_sha,
                &unscoped.head_sha,
                "--",
            ])
            .args(paths)
            .output()
            .unwrap();
        assert!(output.status.success());
        output.stdout
    };
    let selected = expected(&["sub"]);
    assert_eq!(
        read_inline_diff(&repo, &scoped, selected.len()).unwrap(),
        selected
    );
    assert_eq!(
        read_inline_diff(&repo, &scoped, selected.len() - 1),
        Err(InlineDiffError::TooLarge)
    );
    assert_eq!(
        read_inline_diff(&repo, &unscoped, 262144).unwrap(),
        expected(&[])
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn completed_collection_is_not_retimed_at_the_deadline_boundary() {
    let deadline = Instant::now();
    let samples = Cell::new(0);
    let ready = Cell::new(false);
    let now = || {
        samples.set(samples.get() + 1);
        if samples.get() > 2 {
            deadline
        } else {
            deadline - Duration::from_nanos(1)
        }
    };
    let completed =
        wait_before_deadline(deadline, now, |_| ready.set(true), || Ok(ready.get())).unwrap();
    assert!(completed);
    assert!(ready.get(), "must have waited for completion");
    assert_eq!(samples.get(), 2, "do not resample after observing success");
}

#[test]
fn completion_at_or_after_the_deadline_gets_no_grace() {
    let deadline = Instant::now();
    for delay in [Duration::ZERO, Duration::from_nanos(1)] {
        let completed = wait_before_deadline(
            deadline,
            || deadline + delay,
            |_| panic!("deadline cannot add a sleep"),
            || Ok(true),
        )
        .unwrap();
        assert!(!completed);
    }
}

#[cfg(unix)]
#[test]
fn collection_errors_terminate_and_reap_the_owned_child() {
    for (mode, fail_at, expected_polls) in [
        ("closed", 2, 3),
        ("closed", 1, 2),
        ("hung", 2, 2),
        ("hung", 0, 1),
    ] {
        let (root, mut child, mut control) = race::producer(mode);
        let pid = child.id() as i32;
        if fail_at == 0 {
            drop(child.stdout.take());
        }
        let (tx, rx) = mpsc::channel();
        let collector = std::thread::spawn(move || {
            let mut polls = 0;
            let result = collect_diff_with_poll(
                child,
                4096,
                if mode == "closed" {
                    Duration::from_secs(30)
                } else {
                    Duration::from_millis(30)
                },
                Instant::now,
                std::thread::sleep,
                |child| {
                    polls += 1;
                    if fail_at != 0 && polls >= fail_at {
                        Err(std::io::ErrorKind::Other.into())
                    } else {
                        child.try_wait()
                    }
                },
            );
            tx.send((result, polls)).unwrap();
        });
        let outcome = rx.recv_timeout(Duration::from_secs(3));
        let reaped = unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) };
        let wait_error = std::io::Error::last_os_error().raw_os_error();
        // Clean up even a failing-first leak or a cleanup-poll error that blocks
        // in wait; record the pre-cleanup result so cleanup cannot pass the test.
        if reaped == 0 {
            unsafe { libc::kill(-pid, libc::SIGKILL) };
            collector.join().unwrap();
            unsafe { libc::waitpid(pid, std::ptr::null_mut(), 0) };
        } else {
            collector.join().unwrap();
        }
        let mut byte = [0];
        assert!(matches!(control.read(&mut byte), Ok(0)));
        assert!(!root.join("drained").exists());
        std::fs::remove_dir_all(root).unwrap();
        let (result, polls) = outcome.expect("collection error must not hang in cleanup");
        assert_eq!(result, Err(InlineDiffError::Git));
        assert_eq!(reaped, -1, "mode={mode} fail_at={fail_at}: leaked child");
        assert_eq!(wait_error, Some(libc::ECHILD));
        assert_eq!(
            polls, expected_polls,
            "must reach collection and cleanup polls"
        );
    }
}
