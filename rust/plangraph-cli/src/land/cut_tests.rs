//! Exercise the cutter through land-train dispatch and a pinned base gate.
use super::build_tests::g;
use super::cut_check_tests::{
    args, fx_with_base_gate, python, real_gate, run_check, stub_gate, Fx,
};

/// Cut the given sources into the fixture's output branch.
fn cut(fx: &Fx, sources: &[&str]) -> Result<Vec<String>, String> {
    super::cli::run_inner(
        fx.p(),
        &args(&[
            "cut",
            "--repo",
            fx.p().to_str().unwrap(),
            "--base",
            &fx.base,
            "--branch",
            "sliced",
            "--commits",
            &sources.join(","),
        ]),
        &python,
    )
}

#[test]
fn cut_keeps_the_trailer_block_and_passes_the_pinned_gate() {
    let fx = real_gate();
    let first = fx.hand_cut("first.txt", "\n(cherry picked from commit old)\n");
    let second = fx.child(&first, "second.txt", "second\n", "");
    let result = cut(&fx, &[&first, &second]).unwrap();
    let head = g(fx.p(), &["rev-parse", "sliced"]);
    assert!(result[0].contains(&head));
    for (rev, source) in [("sliced^", first), ("sliced", second)] {
        let message = g(fx.p(), &["show", "-s", "--format=%B", rev]);
        let trailers = g(fx.p(), &["show", "-s", "--format=%(trailers)", rev]);
        assert!(!message.contains("cherry picked"), "{message}");
        assert!(trailers.contains("Plan-Item: plangraph:X"), "{trailers}");
        assert!(trailers.contains("Writer: "), "{trailers}");
        assert!(
            trailers.contains(&format!("Picked-From: {source}")),
            "{trailers}"
        );
    }
    assert_eq!(g(fx.p(), &["branch", "--show-current"]), "main");
    assert!(g(fx.p(), &["status", "--porcelain"]).is_empty());
    run_check(&fx, &head).unwrap();
}

#[test]
fn cut_refuses_a_hidden_gate_edit_before_a_pick_can_conflict() {
    let fx = fx_with_base_gate(&stub_gate("sys.exit(0)"));
    let first = fx.hand_cut("same.txt", "");
    let bad = fx.child(
        &fx.base,
        "same.txt",
        "this would conflict\n",
        "\n(cherry picked from commit old)\n\nGate-Edit: D-123",
    );
    let error = cut(&fx, &[&first, &bad]).unwrap_err();
    assert!(
        error.contains(&bad) && error.contains("carries a Gate-Edit"),
        "{error}"
    );
    assert_eq!(g(fx.p(), &["for-each-ref", "refs/heads/sliced"]), "");
}

#[test]
fn cut_refuses_an_operator_path_and_a_visible_gate_edit_on_the_source_sha() {
    let fx = fx_with_base_gate(&stub_gate("sys.exit(0)"));
    let visible = fx.hand_cut("visible.txt", "Gate-Edit: D-123");
    let error = cut(&fx, &[&visible]).unwrap_err();
    assert!(error.starts_with(&format!("cut: {visible} carries a Gate-Edit line")));
    let path = "deploy/ci-watch/matrix.toml";
    let protected = fx.hand_cut(path, "");
    let error = cut(&fx, &[&protected]).unwrap_err();
    assert_eq!(
        error,
        format!(
            "cut: {protected} edits the operator-class path {path}; grants are not accepted yet: {}",
            super::cut_gate::GRANT_PRODUCER
        )
    );
}

#[test]
fn cut_leaves_no_branch_if_the_base_gate_refuses_the_result() {
    let fx = fx_with_base_gate(&stub_gate("sys.exit('base gate rejected the range')"));
    let source = fx.hand_cut("first.txt", "");
    let error = cut(&fx, &[&source]).unwrap_err();
    assert!(error.contains("base gate rejected the range"), "{error}");
    assert_eq!(g(fx.p(), &["for-each-ref", "refs/heads/sliced"]), "");
}

#[test]
fn a_branch_created_while_the_gate_runs_is_not_overwritten() {
    for (init, check, expected) in [
        ("branch sliced HEAD", vec!["rev-parse", "sliced"], "base"),
        (
            "symbolic-ref refs/heads/sliced refs/heads/unborn",
            vec!["symbolic-ref", "refs/heads/sliced"],
            "refs/heads/unborn",
        ),
    ] {
        let mut fx = Fx::new();
        let repo = fx.p().to_str().unwrap();
        let gate = stub_gate(&format!(
            "import subprocess; subprocess.run(['git', '-C', {repo:?}, *{init:?}.split()], check=True)"
        ));
        fx.commit_file("tools/ci_commit_gate.py", &gate, "base with racing gate");
        let source = fx.hand_cut("first.txt", "");
        let error = cut(&fx, &[&source]).unwrap_err();
        assert!(error.contains("refs/heads/sliced"), "{error}");
        let expected = if expected == "base" {
            &fx.base
        } else {
            expected
        };
        assert_eq!(g(fx.p(), &check), expected);
    }
}

#[test]
fn cut_reports_success_when_post_publish_cleanup_fails() {
    let result = super::cut::finish(
        Ok("published-id".into()),
        Some("could not remove scratch clone".into()),
        "sliced",
        2,
    )
    .unwrap();
    assert_eq!(
        result,
        [
            "cut sliced 2 commits, head published-id",
            "warning: could not remove scratch clone"
        ]
    );
}

#[test]
fn cut_refuses_duplicate_base_and_branch_flags_before_publishing() {
    let fx = real_gate();
    let source = fx.hand_cut("source.txt", "");
    for (flag, value) in [("--base", fx.base.as_str()), ("--branch", "second-branch")] {
        let mut argv = args(&[
            "cut",
            "--repo",
            fx.p().to_str().unwrap(),
            "--base",
            &fx.base,
            "--branch",
            "sliced",
            "--commits",
            &source,
        ]);
        argv.extend(args(&[flag, value]));
        let result = super::cli::run_inner(fx.p(), &argv, &python);
        assert_eq!(result, Err(format!("cut: duplicate {flag}")));
        assert!(g(
            fx.p(),
            &[
                "for-each-ref",
                "refs/heads/sliced",
                "refs/heads/second-branch"
            ]
        )
        .is_empty());
    }
}
