use super::*;
use crate::io::MockTransport;

fn caps() -> Capabilities {
    Capabilities::from_schema(include_str!("../tests/fixtures/memory.pg"))
}
fn fact(project: &str, kind: &str, slug: &str, content: &str) -> Envelope {
    let mut e = crate::tests::fact();
    e.project = project.into();
    e.kind = kind.into();
    e.slug = slug.into();
    e.content = content.into();
    e
}
fn seeded() -> Memory<MockTransport> {
    let mut m = Memory::new(MockTransport::default());
    for e in [
        fact("global", "Preference", "terse", "Write tersely."),
        fact(
            "plangraph",
            "Rule",
            "rust-only",
            "---\ndescription: \"New code is Rust\"\n---\nbody",
        ),
        fact("other", "Rule", "other-rule", "Not for this project."),
    ] {
        m.remember(&e.project, &e, &caps()).unwrap();
    }
    m
}

#[test]
fn brief_holds_global_and_project_facts_only_with_commits() {
    let mut m = seeded();
    let text = brief(&mut m, "plangraph", DEFAULT_MAX_BYTES).unwrap();
    assert!(text.starts_with(HEADER));
    assert!(text.contains("commits=global@"));
    assert!(text.contains("- [Rule plangraph] rust-only: New code is Rust\n"));
    assert!(text.contains("- [Preference global] terse: Write tersely.\n"));
    assert!(!text.contains("other-rule"));
    assert!(
        text.find("rust-only").unwrap() < text.find("terse").unwrap(),
        "rules first"
    );
}
#[test]
fn brief_omits_superseded_versions() {
    let mut m = seeded();
    let next = fact("plangraph", "Rule", "rust-only", "Rust, second version");
    m.remember("plangraph", &next, &caps()).unwrap();
    let text = brief(&mut m, "plangraph", DEFAULT_MAX_BYTES).unwrap();
    assert!(text.contains("rust-only: Rust, second version"));
    assert!(!text.contains("New code is Rust"));
    assert!(!text.contains("-rev-"));
}
#[test]
fn brief_is_bounded() {
    let mut m = Memory::new(MockTransport::default());
    for i in 0..200 {
        let e = fact(
            "plangraph",
            "Decision",
            &format!("fact-{i}"),
            &"x".repeat(150),
        );
        m.remember("plangraph", &e, &caps()).unwrap();
    }
    let text = brief(&mut m, "plangraph", 2000).unwrap();
    assert!(text.len() <= 2000, "{}", text.len());
    assert!(text.contains("facts=200"));
    assert!(!text.contains("shown=200"));
}
#[test]
fn unavailable_recall_is_an_error_not_an_empty_brief() {
    let mut m = seeded();
    m.transport.outage = true;
    assert_eq!(
        brief(&mut m, "plangraph", DEFAULT_MAX_BYTES),
        Err(Error::Outage)
    );
}
#[test]
fn submit_refuses_secrets_foreign_scopes_and_bad_lines() {
    let mut m = Memory::new(MockTransport::default());
    let good = fact("plangraph", "Rule", "good", "Fine.");
    let secret = fact(
        "plangraph",
        "Rule",
        "leak",
        &format!("{}{}", "sk-", "privatevalue123"),
    );
    let foreign = fact("other", "Rule", "foreign", "Elsewhere.");
    let global = fact("global", "Preference", "pref", "Everywhere.");
    let text = [&good, &secret, &foreign, &global]
        .map(|e| serde_json::to_string(e).unwrap())
        .join("\n")
        + "\nnot json\n";
    let report = submit(&mut m, &caps(), "plangraph", &text);
    assert_eq!(report.verified, 2);
    assert_eq!(
        report.blocked,
        [
            (2, "Refused(Secret)".to_string()),
            (3, "InvalidScope".to_string()),
            (5, "InvalidEnvelope".to_string())
        ]
    );
    assert_eq!(report.exit_code(), 2);
    assert!(m.transport.facts.iter().all(|f| f.envelope.slug != "leak"));
}
#[test]
fn submit_outage_exits_nonzero_and_lines_are_bounded() {
    let mut m = Memory::new(MockTransport::default());
    m.transport.outage = true;
    let line = serde_json::to_string(&fact("plangraph", "Rule", "a", "b")).unwrap();
    let report = submit(&mut m, &caps(), "plangraph", &line);
    assert_eq!(report.exit_code(), 1);
    m.transport.outage = false;
    let many = vec![line; MAX_SUBMIT_LINES + 1].join("\n");
    let report = submit(&mut m, &caps(), "plangraph", &many);
    assert_eq!(
        report.blocked,
        [(MAX_SUBMIT_LINES + 1, "TooManyLines".to_string())]
    );
}
