//! Group confirmed review findings for the writer while preserving their verdict order IDs.
use crate::pre_review::{finding_description, finding_head};
use std::{collections::BTreeMap, fmt::Write};

/// Extract the finding's file citation, with the entry point as a fallback.
fn file(line: &str) -> Option<&str> {
    let (_, tail) = finding_head(line)?;
    crate::round_progress::file(tail).or_else(|| {
        tail.rsplit_once(" - ENTRY POINT ")
            .and_then(|(_, entry)| crate::round_progress::file(entry))
    })
}

/// Group findings for the writer, with IDs bound to the unmodified verdict.
pub(super) fn grouped(text: &str) -> String {
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    for (index, line) in text
        .lines()
        .filter(|line| finding_description(line).is_some())
        .enumerate()
    {
        groups
            .entry(file(line).unwrap_or_default())
            .or_default()
            .push((index + 1, line));
    }
    let unlocated = groups.remove("");
    let mut output = String::new();
    let mut render = |heading: &str, rows: Vec<(usize, &str)>| {
        let label = if rows.len() == 1 {
            "finding"
        } else {
            "findings"
        };
        let numbers = rows
            .iter()
            .map(|(number, _)| number.to_string())
            .collect::<Vec<_>>();
        writeln!(output, "{heading}: {label} {}", numbers.join(", ")).unwrap();
        for (number, line) in rows {
            writeln!(output, "Finding {number} | {line}").unwrap();
        }
    };
    for (path, findings) in groups {
        render(&format!("File {path}"), findings);
    }
    if let Some(findings) = unlocated {
        render("Findings without a file\nNo file cited", findings);
    }
    output
}
