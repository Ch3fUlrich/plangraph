//! The keeper command that brings a recurring lesson back into the plan.
//!
//! The keeper's verbs depend on the item's state: a live item takes an incident, an item in
//! review goes back to its claimant with `reopen` (which needs a recorded decision), and a
//! cancelled or done item is locked, so a successor item that carries the lesson is defined.

use super::Lesson;
use serde_json::json;

const TITLE_CHARS: usize = 200;

pub fn command(lesson: &Lesson, note: &str) -> String {
    let reason = format!("recurrence {}: {}", lesson.recurrences, note.trim());
    match lesson.keeper_state.as_str() {
        "open" | "claimed" => format!("pg incident {} --text {}", lesson.key, quote(&reason)),
        "in_review" => format!(
            "pg reopen {} D-NNN --reason {}",
            lesson.key,
            quote(&reason)
        ),
        _ => successor(lesson, note),
    }
}

fn successor(lesson: &Lesson, note: &str) -> String {
    let (project, id) = lesson
        .key
        .split_once(':')
        .unwrap_or(("plangraph", lesson.key.as_str()));
    let new_id = format!("{id}-RECUR-{}", lesson.recurrences);
    let title: String = format!("Recurred: {}", lesson.title)
        .chars()
        .take(TITLE_CHARS)
        .collect();
    let definition = json!([{
        "project": project,
        "id": new_id,
        "title": title,
        "description": format!(
            "Recurrence {} of {} (lessons/catalogue.jsonl): {}\nWhy: {}\nCause: {}\nHow: {}",
            lesson.recurrences,
            lesson.key,
            note.trim(),
            lesson.symptom,
            lesson.cause,
            lesson.fix
        ),
        "done_criteria": format!(
            "a test reproduces the recurrence of {} and passes with the fix merged",
            lesson.key
        ),
    }]);
    let file = format!("{new_id}.json");
    format!(
        "printf '%s\\n' {} > {file} && pg define --file {file}",
        quote(&definition.to_string())
    )
}

/// Single-quote for a POSIX shell: a quote inside becomes `'\''`.
fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}
