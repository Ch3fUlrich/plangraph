use super::*;

/// A raw Git binary patch requires repository tools even without an omission flag.
#[test]
fn review_regression_split_inline_refuses_unmarked_binary_patch() {
    let file = core::MeasuredPatch {
        paths: vec!["blob.bin".into()],
        bytes: b"diff --git a/blob.bin b/blob.bin\nGIT binary patch\nliteral 1\n".to_vec(),
        item: None,
        generated: false,
        omitted: false,
    };
    let error = require_inline_safe(Path::new("."), &[file]).unwrap_err();
    assert!(error.into_error_data().message.contains("binary patch"));
}
