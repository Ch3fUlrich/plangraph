use super::*;

#[test]
fn later_review_of_the_same_head_is_refused_before_routing() {
    let directory = tempfile::tempdir().unwrap();
    let (mut host, _, _) = super::sandbox_tests::fixture_host(&directory);
    let head = host.git(&["rev-parse", "HEAD"]).unwrap();
    let previous = json!({"head": head, "verdict": "REQUEST_CHANGES", "text": "fixture"});
    let reason = host.review_run(&head, Some(&previous)).unwrap_err();
    assert!(reason.starts_with("NO-NEW-COMMITS"), "{reason}");
    assert_eq!(host.reviews_started, 0);
}

#[test]
fn cli_review_compares_resolved_progress_before_fetching() {
    use plangraph_cli::review;
    let directory = tempfile::tempdir().unwrap();
    let (host, _, cwd) = super::sandbox_tests::fixture_host(&directory);
    let reviewed = host.git(&["rev-parse", "HEAD"]).unwrap();
    let args = [
        "--repo".into(),
        cwd.to_string_lossy().into_owned(),
        "--head".into(),
        "HEAD".into(),
        "--previous-head".into(),
        reviewed,
        "--base".into(),
        "HEAD".into(),
    ];
    let parsed = review::parse_args(&args).unwrap().unwrap();
    let refusal = review::execute(&parsed).unwrap_err();
    assert!(refusal.starts_with("NO-NEW-COMMITS"), "{refusal}");
}
