use super::*;

#[test]
fn round_two_repository_endpoint_cannot_select_the_key_destination() {
    assert!(approved_source(SOURCE_URL, None).is_ok());
    assert!(approved_source("https://example.invalid/api", None).is_err());
    assert!(approved_source("https://artificialanalysis.ai@example.invalid/api", None).is_err());
}
