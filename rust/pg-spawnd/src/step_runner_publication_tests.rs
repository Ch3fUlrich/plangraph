use super::*;
const BRANCH: &str = "lane/fixture";
const REPO: &str = "demo/repo";

/// A bound draft is created on exact absence and verified even after a lost create reply.
#[test]
fn bound_draft_creates_and_verifies_after_absence() {
    let head = "a".repeat(40);
    let mut calls = Vec::new();
    let pr = bound_draft_pr(
        BRANCH,
        Some(&head),
        Some(REPO),
        Some("main"),
        "title",
        "body",
        |args| {
            calls.push(args.to_vec());
            match calls.len() {
                1 => Ok("[]".into()),
                2 => Err("lost create reply".into()),
                3 => Ok(serde_json::json!([{"number":41,"headRefName":BRANCH,
                "headRefOid":head,"isCrossRepository":false,"isDraft":true,"state":"OPEN","baseRefName":"main"}])
                .to_string()),
                _ => panic!("unexpected forge command {args:?}"),
            }
        },
    )
    .unwrap();
    assert_eq!(pr, 41);
    assert_eq!(calls[0], calls[2]);
    assert_eq!(
        calls[0][..9],
        ["gh", "pr", "list", "--repo", REPO, "--head", BRANCH, "--state", "all"]
    );
    assert_eq!(
        calls[1],
        [
            "gh", "pr", "create", "--draft", "--head", BRANCH, "--title", "title", "--body",
            "body", "--base", "main", "--repo", REPO
        ]
    );
}

/// Mismatches and failed reads never start a draft creation.
#[test]
fn bound_draft_refuses_unverified_absence() {
    let head = "a".repeat(40);
    for (reply, message) in [
        (Err("lookup failed".into()), "lookup failed"),
        (
            Ok("[{\"number\":41,\"headRefOid\":\"changed\"}]".into()),
            "differs from the accepted publication",
        ),
        (Ok("invalid".into()), "invalid pull request lookup"),
    ] {
        let mut calls = 0;
        let refusal = bound_draft_pr(
            BRANCH,
            Some(&head),
            Some(REPO),
            None,
            "title",
            "body",
            |args| {
                calls += 1;
                assert_eq!(args[..3], ["gh", "pr", "list"]);
                reply.clone()
            },
        )
        .unwrap_err();
        assert!(refusal.contains(message), "{refusal}");
        assert_eq!(calls, 1);
    }
}

/// A partial identity must be refused before the forge is contacted.
#[test]
fn bound_draft_refuses_partial_identity() {
    for (head, repo) in [(Some("fixture-head"), None), (None, Some(REPO))] {
        let error = bound_draft_pr(BRANCH, head, repo, None, "title", "body", |args| {
            panic!("unbound forge command {args:?}")
        })
        .unwrap_err();
        assert!(error.contains("head and repository"), "{error}");
    }
}
