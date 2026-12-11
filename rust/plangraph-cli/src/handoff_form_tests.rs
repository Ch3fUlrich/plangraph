use super::*;

fn good() -> String {
    let mut text = String::from("# Handoff · attended · attended-0412 · 2026-12-11T09:30Z\n");
    for heading in HEADINGS {
        text.push_str(&format!("## {heading}\n- none\n"));
    }
    text
}

fn with_section(heading: &str, body: &str) -> String {
    good().replace(
        &format!("## {heading}\n- none\n"),
        &format!("## {heading}\n{body}\n"),
    )
}

#[test]
fn the_form_with_every_section_none_passes() {
    assert_eq!(check_text(&good()), Vec::<String>::new());
}

#[test]
fn a_filled_form_with_branch_lines_passes() {
    let text = with_section(
        "Branches",
        "- main abc1234 CI 99, green\n- beta-2 def5678 PR#7 CI 100, running\n- alpha 1234abc tests green\n- not in alpha: 5 deadbee waits for the owner",
    );
    assert_eq!(check_text(&text), Vec::<String>::new());
}

#[test]
fn a_wrong_first_line_is_refused() {
    for title in [
        "# Handoff · attended · attended-0412 · 2026-12-11 09:30",
        "# Handoff · attended · 2026-12-11T09:30Z",
        "Handoff · attended · attended-0412 · 2026-12-11T09:30Z",
    ] {
        let text = good().replacen(good().lines().next().unwrap(), title, 1);
        let reasons = check_text(&text);
        assert!(
            reasons.iter().any(|r| r.starts_with("line 1 must be")),
            "{title}: {reasons:?}"
        );
    }
    assert!(!check_text("").is_empty());
}

#[test]
fn another_heading_or_order_is_refused() {
    let renamed = good().replace("## Traps", "## Notes");
    assert!(check_text(&renamed)
        .iter()
        .any(|r| r.contains("headings must be exactly")));
    let missing = good().replace("## Reviews\n- none\n", "");
    assert!(check_text(&missing)
        .iter()
        .any(|r| r.contains("headings must be exactly")));
    let swapped = good().replace(
        "## Writers\n- none\n## Reviews\n- none\n",
        "## Reviews\n- none\n## Writers\n- none\n",
    );
    assert!(check_text(&swapped)
        .iter()
        .any(|r| r.contains("headings must be exactly")));
}

#[test]
fn an_empty_section_needs_none() {
    let text = good().replace("## Writers\n- none\n", "## Writers\n\n");
    assert_eq!(
        check_text(&text),
        vec!["section `Writers` is empty; write `- none`"]
    );
}

#[test]
fn more_than_a_hundred_lines_are_refused() {
    let text = with_section("Traps", &"- a trap\n".repeat(100));
    assert!(check_text(&text).iter().any(|r| r.contains("at most 100")));
}

#[test]
fn the_recurring_wake_up_is_not_checked() {
    let text = with_section(
        "Do now",
        "1. Wake up every 15 minutes: `plangraph wait --tick`",
    );
    assert_eq!(check_text(&text), Vec::<String>::new());
}

#[test]
fn a_branch_line_with_another_name_is_refused() {
    for line in [
        "- train-main abc CI 1",
        "- gamma abc CI 1",
        "- beta2 abc",
        "main abc",
    ] {
        let text = with_section("Branches", line);
        let reasons = check_text(&text);
        let hit = reasons.iter().any(|r| r.contains("`## Branches` line"));
        // `main abc` has no bullet but does start with a fixed name.
        assert_eq!(hit, line != "main abc", "{line}: {reasons:?}");
    }
}

#[test]
fn retired_names_are_refused_outside_backticks() {
    let text = with_section(
        "Traps",
        "- the side-main holds it\n- train-1211a is landing",
    );
    let reasons = check_text(&text);
    assert_eq!(reasons.len(), 2, "{reasons:?}");
    assert!(reasons[0].contains("side-main") && reasons[1].contains("train-1211a"));
    let quoted = with_section(
        "Traps",
        "- PR title `train-1211a landing` and `side-main`\n- ```\ntrain-1211b\n```",
    );
    assert_eq!(check_text(&quoted), Vec::<String>::new());
}

#[test]
fn the_command_exit_codes() {
    let dir = std::env::temp_dir().join(format!("handoff-form-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let ok = dir.join("ok.md");
    let bad = dir.join("bad.md");
    std::fs::write(&ok, good()).unwrap();
    std::fs::write(&bad, "nothing\n").unwrap();
    let arg = |p: &Path| vec!["check".to_string(), p.display().to_string()];
    assert_eq!(run(&arg(&ok)), 0);
    assert_eq!(run(&arg(&bad)), 1);
    assert_eq!(run(&arg(&dir.join("missing.md"))), 1);
    assert_eq!(run(&[]), 2);
    assert_eq!(run(&["verify".to_string(), "x".to_string()]), 2);
    std::fs::remove_dir_all(&dir).unwrap();
}
