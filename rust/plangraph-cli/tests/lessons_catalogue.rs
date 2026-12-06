//! The committed lesson catalogue parses and every line carries the required fields.
use std::collections::HashSet;
use std::path::Path;

#[test]
fn committed_catalogue_parses_with_every_required_field_and_unique_keys() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../lessons/catalogue.jsonl");
    let text = std::fs::read_to_string(&path).unwrap();
    let lessons = plangraph_cli::lessons::parse_catalogue(&text).unwrap();
    assert!(!lessons.is_empty());
    assert_eq!(lessons.len(), text.lines().count());
    let mut keys = HashSet::new();
    for lesson in &lessons {
        assert!(keys.insert(lesson.key.as_str()), "duplicate {}", lesson.key);
        assert!(lesson.key.contains(':'), "{} has no project", lesson.key);
    }
}

#[test]
fn parse_catalogue_names_the_line_and_the_missing_field() {
    let error = plangraph_cli::lessons::parse_catalogue(
        "{\"key\":\"p:A\",\"title\":\"t\",\"symptom\":\"s\",\"cause\":\"c\",\"fix\":\"f\",\
         \"enforced_by\":null,\"keeper_state\":\"open\",\"class\":\"CANCEL\",\
         \"merged_into\":null,\"first_seen\":null}\n",
    )
    .unwrap_err();
    assert!(error.contains("line 1"), "{error}");
    assert!(error.contains("recurrences"), "{error}");
}

#[test]
fn parse_catalogue_refuses_an_empty_cause() {
    let error = plangraph_cli::lessons::parse_catalogue(
        "{\"key\":\"p:A\",\"title\":\"t\",\"symptom\":\"s\",\"cause\":\"\",\"fix\":\"f\",\
         \"enforced_by\":null,\"keeper_state\":\"open\",\"class\":\"CANCEL\",\
         \"merged_into\":null,\"first_seen\":null,\"recurrences\":0}\n",
    )
    .unwrap_err();
    assert!(error.contains("cause"), "{error}");
}
