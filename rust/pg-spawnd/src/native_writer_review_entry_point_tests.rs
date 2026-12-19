use super::review_verdict;

/// A change request needs a finding outside quotes and code blocks.
#[test]
fn follow_up_change_requests_require_an_unquoted_finding() {
    let paths = ["src/lib.rs".to_owned()];
    let finding = "MED src/lib.rs:3 - broken - ENTRY POINT src/main.rs:9";
    for verdict in ["REQUEST_CHANGES", "REJECT"] {
        for evidence in [
            String::new(),
            format!("> {finding}\n"),
            format!("```text\n{finding}\n```\n"),
        ] {
            let text = format!("{evidence}VERDICT: {verdict}\n");
            let result = review_verdict(&text, "head", &paths);
            assert_eq!(result["verdict"], "no_verdict", "{text}");
        }
    }
}

/// A valid change request reaches finding grouping even outside the changed paths.
#[test]
fn alpha_regression_native_change_requests_can_cite_an_unchanged_caller() {
    let paths = ["src/lib.rs".to_owned()];
    for verdict in ["REQUEST_CHANGES", "REJECT"] {
        let text = format!("MED src/unchanged.rs:3 - broken - fix it - ENTRY POINT src/main.rs:9\nVERDICT: {verdict}\n");
        assert_eq!(
            review_verdict(&text, "head", &paths)["verdict"],
            "REQUEST_CHANGES"
        );
    }
}

#[test]
fn review_refuses_a_finding_missing_its_entry_point() {
    let paths = ["src/lib.rs".to_owned()];
    for finding in [
        "MED src/lib.rs:3 - broken - fix it",
        "1. **HIGH** src/lib.rs:3 - broken - fix it - ENTRY POINT src/main.rs:0",
        "NEW-REQ src/lib.rs:3 - incomplete proof - show it - ENTRY POINT none",
        "LOW src/lib.rs:3 - confusing - clarify - ENTRY POINT ../outside.rs:9",
    ] {
        let text = format!("{finding}\nVERDICT: REQUEST_CHANGES\n");
        assert_eq!(
            review_verdict(&text, "head", &paths)["reason"],
            "finding missing entry point"
        );
    }
    let cited = "MED src/lib.rs:3 - broken - fix it - ENTRY POINT `src/main.rs:9`\nVERDICT: REQUEST_CHANGES\n";
    assert_eq!(
        review_verdict(cited, "head", &paths)["verdict"],
        "REQUEST_CHANGES"
    );
    let examples =
        format!("```text\nHIGH example.rs:1 - fixture\n```\n> MED example.rs:2 - quoted\n{cited}");
    assert_eq!(
        review_verdict(&examples, "head", &paths)["verdict"],
        "REQUEST_CHANGES"
    );
}
