//! `plangraph handoff-form check <handoff.md>`: the fixed form of the handoff file that
//! `skills/fleet-handoff/SKILL.md` prescribes, enforced as code so no session hands over in
//! another form. Exit 0 is fine, exit 1 prints one plain reason per line, exit 2 is usage.
//! The recurring wake-up step is deliberately not checked.

use regex::Regex;
use std::path::Path;

/// The handoff headings in order. The one source of the list: a test reads the code block of
/// `skills/fleet-handoff/SKILL.md` and asserts it carries the same headings in the same order.
pub const HEADINGS: [&str; 8] = [
    "Read first",
    "Owner orders not yet in the skill",
    "Do now",
    "Branches",
    "Writers",
    "Reviews",
    "Open for the owner",
    "Traps",
];

/// The longest handoff file, in lines.
pub const MAX_LINES: usize = 100;

/// The branch names a `## Branches` line may start with (the fixed names of the attended skill).
const BRANCH_NAMES: [&str; 4] = ["main", "beta", "beta-2", "alpha"];

/// Run the subcommand with the arguments after `handoff-form`; returns the exit code.
pub fn run(args: &[String]) -> i32 {
    let [check, path] = args else {
        return usage();
    };
    if check != "check" {
        return usage();
    }
    let text = match std::fs::read_to_string(Path::new(path)) {
        Ok(text) => text,
        Err(error) => {
            println!("cannot read {path}: {error}");
            return 1;
        }
    };
    let reasons = check_text(&text);
    for reason in &reasons {
        println!("{reason}");
    }
    i32::from(!reasons.is_empty())
}

fn usage() -> i32 {
    eprintln!("usage: plangraph handoff-form check <handoff.md>");
    2
}

/// Every reason the text is not in the fixed handoff form; empty when it is.
pub fn check_text(text: &str) -> Vec<String> {
    let lines: Vec<&str> = text.lines().collect();
    let mut reasons = Vec::new();
    if lines.len() > MAX_LINES {
        reasons.push(format!(
            "{} lines; at most {MAX_LINES} are allowed",
            lines.len()
        ));
    }
    let title =
        Regex::new(r"^# Handoff · [^·]*[^·\s] · [^·]*[^·\s] · \d{4}-\d{2}-\d{2}T\d{2}:\d{2}Z$")
            .expect("static pattern");
    if !lines
        .first()
        .is_some_and(|line| title.is_match(line.trim_end()))
    {
        reasons.push(
            "line 1 must be `# Handoff · <role> · <session> · <YYYY-MM-DDTHH:MMZ>`".to_string(),
        );
    }
    let sections = sections(&lines);
    let found: Vec<&str> = sections.iter().map(|(name, _)| name.as_str()).collect();
    if found != HEADINGS {
        reasons.push(format!(
            "the `## ` headings must be exactly, in order: {}; found: {}",
            HEADINGS.join(" | "),
            if found.is_empty() {
                "none".to_string()
            } else {
                found.join(" | ")
            }
        ));
    }
    for (name, body) in &sections {
        if body.iter().all(|line| line.trim().is_empty()) {
            reasons.push(format!("section `{name}` is empty; write `- none`"));
        }
        if name == "Branches" {
            branch_reasons(body, &mut reasons);
        }
    }
    retired_reasons(&lines, &mut reasons);
    reasons
}

/// The `## ` sections outside code fences: heading text and the lines up to the next heading.
fn sections<'a>(lines: &[&'a str]) -> Vec<(String, Vec<&'a str>)> {
    let mut out: Vec<(String, Vec<&str>)> = Vec::new();
    let mut fenced = false;
    for line in lines {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
        } else if !fenced {
            if let Some(name) = line.strip_prefix("## ") {
                out.push((name.trim().to_string(), Vec::new()));
                continue;
            }
        }
        if let Some((_, body)) = out.last_mut() {
            body.push(line);
        }
    }
    out
}

/// A Branches bullet must start with a fixed branch name or `not in alpha:`; `- none` is fine.
fn branch_reasons(body: &[&str], reasons: &mut Vec<String>) {
    for line in body {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed == "- none" || line.starts_with(char::is_whitespace) {
            continue;
        }
        let name = trimmed.strip_prefix("- ").unwrap_or(trimmed);
        let first = name.split_whitespace().next().unwrap_or("");
        if !BRANCH_NAMES.contains(&first) && !name.starts_with("not in alpha:") {
            reasons.push(format!(
                "`## Branches` line `{trimmed}` must start with main, beta, beta-2, alpha or `not in alpha:`"
            ));
        }
    }
}

/// `side-main` and dated train names are retired; text inside backticks (a sha, a PR title) is exempt.
fn retired_reasons(lines: &[&str], reasons: &mut Vec<String>) {
    let ticks = Regex::new(r"`[^`]*`").expect("static pattern");
    let retired = Regex::new(r"side-main|train-\d{4}[A-Za-z]").expect("static pattern");
    let mut fenced = false;
    for (index, line) in lines.iter().enumerate() {
        if line
            .trim_start()
            .trim_start_matches("- ")
            .starts_with("```")
        {
            fenced = !fenced;
            continue;
        }
        if fenced {
            continue;
        }
        let bare = ticks.replace_all(line, "");
        if let Some(hit) = retired.find(&bare) {
            reasons.push(format!(
                "line {}: retired name `{}`; say beta or alpha",
                index + 1,
                hit.as_str()
            ));
        }
    }
}

#[cfg(test)]
#[path = "handoff_form_tests.rs"]
mod tests;
