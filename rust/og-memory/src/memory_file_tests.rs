use super::*;

fn file(claude_type: &str) -> String {
    format!(
        "---\nname: x\ndescription: \"A one-line hook\"\nmetadata:\n  node_type: memory\n  type: {claude_type}\n---\n\nBody text.\n"
    )
}

#[test]
fn four_claude_types_map_to_four_kinds() {
    for (t, kind) in [
        ("user", "Preference"),
        ("feedback", "Rule"),
        ("project", "Decision"),
        ("reference", "Convention"),
    ] {
        let parsed = parse("a-fact.md", file(t).as_bytes()).unwrap();
        assert_eq!(parsed.kind, kind);
        assert_eq!(parsed.slug, "a-fact");
        assert_eq!(parsed.description.as_deref(), Some("A one-line hook"));
        assert_eq!(parsed.content, file(t), "content keeps the whole file");
        assert_eq!(parsed.hash, content_hash(file(t).as_bytes()));
    }
}
#[test]
fn top_level_and_quoted_types_are_read() {
    let text = "---\nname: x\ntype: \"feedback\"\n---\nbody\n";
    assert_eq!(parse("x.md", text.as_bytes()).unwrap().kind, "Rule");
}
#[test]
fn malformed_and_missing_frontmatter_are_blocked() {
    for (text, want) in [
        ("no frontmatter\n", FileBlock::MissingFrontmatter),
        (
            "---\ntype: user\nbody without a closing line\n",
            FileBlock::MalformedFrontmatter,
        ),
        ("---\ntype: user\n", FileBlock::MalformedFrontmatter),
        ("---\nname: x\n---\nbody\n", FileBlock::MissingType),
        ("---\ntype:\n---\nbody\n", FileBlock::MissingType),
        ("---\ntype: diary\n---\nbody\n", FileBlock::UnknownType),
    ] {
        assert_eq!(parse("x.md", text.as_bytes()), Err(want), "{text}");
    }
}
#[test]
fn duplicate_keys_and_unreadable_yaml_are_malformed() {
    for text in [
        "---\ntype: user\ntype: project\n---\nbody\n",
        "---\nmetadata:\n  type: user\n  type: project\n---\nbody\n",
        "---\ntype: user\nmetadata:\n  type: project\n---\nbody\n",
        "---\ndescription: \"unterminated\ntype: user\n---\nbody\n",
        "---\ntags: [one\ntype: user\n---\nbody\n",
        "---\ndescription: a: b\ntype: user\n---\nbody\n",
        "---\n: user\n---\nbody\n",
        "---\n\ttype: user\n---\nbody\n",
    ] {
        assert_eq!(
            parse("x.md", text.as_bytes()),
            Err(FileBlock::MalformedFrontmatter),
            "{text}"
        );
    }
}
#[test]
fn folded_values_and_list_items_are_not_malformed() {
    let text = "---\ndescription: >\n  folded line\ntags:\n- one\ntype: project\n---\nbody\n";
    assert_eq!(parse("x.md", text.as_bytes()).unwrap().kind, "Decision");
}
#[test]
fn unicode_names_and_bodies_are_kept() {
    let text = format!("{}Grüße, 日本語 ✓\n", file("user"));
    let parsed = parse("Übersicht über Größe.md", text.as_bytes()).unwrap();
    assert_eq!(parsed.slug, "bersicht-ber-gr-e");
    assert!(parsed.content.ends_with("日本語 ✓\n"));
    let only_unicode = parse("日本語.md", text.as_bytes()).unwrap();
    assert_eq!(only_unicode.slug, format!("memory-{}", &parsed.hash[..8]));
}
#[test]
fn long_bodies_pass_until_the_limit() {
    let head = file("project");
    let body = "x".repeat(MAX_FILE_BYTES - head.len());
    let text = format!("{head}{body}");
    assert_eq!(
        parse("long.md", text.as_bytes()).unwrap().content.len(),
        MAX_FILE_BYTES
    );
    let over = format!("{text}y");
    assert_eq!(parse("long.md", over.as_bytes()), Err(FileBlock::TooLarge));
}
#[test]
fn invalid_utf8_is_blocked() {
    let mut bytes = file("user").into_bytes();
    bytes.push(0xff);
    assert_eq!(parse("x.md", &bytes), Err(FileBlock::NotUtf8));
}
#[test]
fn content_hash_is_stable_letters_that_redaction_keeps() {
    let hash = content_hash(b"memory");
    assert_eq!(hash.len(), 64);
    assert!(hash.bytes().all(|b| (b'a'..=b'p').contains(&b)));
    assert_eq!(hash, content_hash(b"memory"));
    assert_ne!(hash, content_hash(b"memory2"));
    assert_eq!(pg_worker_core::redact::redact(&hash), hash);
}
#[test]
fn slugify_collapses_and_trims() {
    assert_eq!(slugify("Batch_Apply--Allowance "), "batch-apply-allowance");
    assert_eq!(slugify("--a..b--"), "a-b");
    assert_eq!(slugify("___"), "");
    assert!(crate::slug_ok(&slugify("Operator Orders 2026-11-12")));
}
