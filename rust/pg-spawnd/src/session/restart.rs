mod card;
pub mod cli;
pub mod lifecycle;
#[cfg(test)]
mod lifecycle_tests;
pub mod retire;
pub mod shutdown;
mod stalled;
pub mod successor;

use super::{
    paths::{io_text, Paths},
    policy, read_writer_prompt, settings, Caps, Request,
};
use regex::Regex;
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    sync::LazyLock,
};

pub(super) struct Restart {
    pub card: PathBuf,
    pub handoff: PathBuf,
    pub prompt: String,
}

pub(super) fn prepare(
    request: &Request,
    paths: &Paths,
    active_policy: Option<&Value>,
) -> Result<Option<Restart>, String> {
    let args = &request.args;
    if !args.respawn {
        return Ok(None);
    }
    let Some(card) = card::newest(request, paths)? else {
        return Ok(None);
    };
    let caps = policy::select_caps(active_policy, &args.role, request.override_cap.as_ref()).caps;
    let supplied = Path::new(&args.prompt);
    let supplied = read_writer_prompt(supplied)
        .map_err(|e| format!("prompt file: {}", io_text(&e, supplied)))?;
    let window = settings::effective_window(caps.hard);
    let cwd = Path::new(&args.cwd);
    // Older text in a prompt never refuses a restart: the launcher writes the correct
    // preamble itself. What disagrees with it is reported as a warning.
    let mut warnings = Vec::new();
    // The caller's chosen handoff: a leading restart line naming a readable file.
    let mut card = card;
    if let Some(chosen) = chosen_handoff(&supplied, cwd, &paths.home).filter(|c| *c != card.handoff)
    {
        // The card belongs to the chosen handoff, never to another handoff's pair.
        card.path = chosen.with_extension("card.md");
        if !card.path.is_file() {
            warnings.push(format!(
                "no card {} for the chosen handoff",
                card.path.display()
            ));
        }
        card.handoff = chosen;
    }
    for named in handoff_paths(&supplied) {
        let path = card::absolute(cwd, &paths.home, named);
        if path != card.handoff {
            warnings.push(format!(
                "handoff {named}; expected {}",
                card.handoff.display()
            ));
        }
    }
    if let Err(mismatch) = check_caps(&supplied, caps, &window) {
        warnings.push(mismatch);
    }
    for warning in &warnings {
        eprintln!("fleet-launch: warning: prompt text is outdated and ignored: {warning}");
    }
    const RESTART_PREFIX: &str = "Restart from handoff ";
    const WINS: &str = "This preamble is current and wins over any older handoff path, caps or window named below.\n";
    let mut prompt = format!(
        "{RESTART_PREFIX}{}. Run `plangraph resume-digest --role {}` first.\n\nModel: {}\nEffort: {}\nCaps: handoff {}, hard {}.\n",
        card.handoff.display(), super::paths::shell_quote(&args.role), args.model, args.effort,
        caps.handoff, caps.hard
    );
    // The watchdog supplies a restart line and a blank separator. A forwarded
    // Rust restart can already carry the entire generated preamble.
    let body = supplied
        .strip_prefix(&format!("{prompt}{WINS}"))
        .or_else(|| supplied.strip_prefix(&prompt))
        .or_else(|| {
            supplied
                .starts_with(RESTART_PREFIX)
                .then(|| supplied.split_once('\n').map_or("", |(_, body)| body))
        })
        .map_or(supplied.as_str(), |body| {
            body.strip_prefix('\n').unwrap_or(body)
        });
    if !warnings.is_empty() {
        prompt.push_str(WINS);
    }
    if !body.is_empty() {
        prompt.push('\n');
        prompt.push_str(body);
    }
    Ok(Some(Restart {
        card: card.path,
        handoff: card.handoff,
        prompt,
    }))
}

/// The file a leading "Restart from handoff X" line names, when it is readable.
fn chosen_handoff(supplied: &str, cwd: &Path, home: &Path) -> Option<PathBuf> {
    let line = supplied
        .starts_with("Restart from handoff ")
        .then(|| supplied.lines().next())??;
    let named = handoff_paths(line).next()?;
    let path = card::absolute(cwd, home, named);
    path.is_file().then_some(path)
}

static MD_PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"`([^`\r\n]+\.md)`|\]\(([^)\r\n]+\.md)\)|([^\s`"'<>()\[\],;]+\.md)\b"#).unwrap()
});

fn handoff_paths(text: &str) -> impl Iterator<Item = &str> {
    MD_PATH.captures_iter(text).filter_map(|m| {
        let matched = m.get(0)?;
        let path = (1..=3).find_map(|n| m.get(n))?.as_str();
        let prefix = text[..matched.start()]
            .rsplit('\n')
            .next()?
            .trim_end()
            .to_ascii_lowercase();
        let named = path.to_ascii_lowercase();
        let introduced = [
            "handoff",
            "handoff:",
            "handoff path:",
            "handoff =",
            "handoff path =",
        ]
        .iter()
        .any(|end| prefix.ends_with(end))
            || prefix.rsplit_once('[').is_some_and(|(before, label)| {
                label.trim() == "handoff" || before.trim_end().ends_with("handoff:")
            });
        (introduced && !named.ends_with(".card.md")).then_some(path)
    })
}

fn check_caps(prompt: &str, caps: Caps, window: &str) -> Result<(), String> {
    static PAIR: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"(?i)(?:--ctx-guard[\s=]+|\b(?:caps|(?:ctx|context|live)\s+guard)\s*[:=]?\s*)(?:handoff\s+)?([0-9_]+[km]?)\s*[,/]\s*(?:hard\s+)?([0-9_]+[km]?)"
    ).unwrap()
    });
    static SINGLE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r#"(?ix)
        \b(AUTOOS_CTX_HANDOFF|AUTOOS_CTX_HARD|CLAUDE_CODE_AUTO_COMPACT_WINDOW|CLAUDE_CODE_IDLE_COMPACT_MIN_TOKENS)
            \s*[:=]\s*["']?([0-9][0-9_,]*[km]?)
        |
        \b((?:handoff|hard)\s+(?:cap|threshold)|compact(?:ion)?\s+window)
            \s*(?:above\s+|at\s+|is\s+|of\s+|[:=]\s*)?([0-9][0-9_,]*[km]?)
        "#
    ).unwrap()
    });
    for m in PAIR.captures_iter(prompt) {
        if number(&m[1]) != Some(caps.handoff) || number(&m[2]) != Some(caps.hard) {
            let handoff = number(&m[1]).map_or_else(|| m[1].to_owned(), |n| n.to_string());
            let hard = number(&m[2]).map_or_else(|| m[2].to_owned(), |n| n.to_string());
            return Err(format!(
                "caps {handoff},{hard}; expected {},{}",
                caps.handoff, caps.hard
            ));
        }
    }
    for m in SINGLE.captures_iter(prompt) {
        let index = if m.get(1).is_some() { 1 } else { 3 };
        let label = m[index].to_ascii_lowercase();
        let value = m[index + 1].trim_end_matches(',');
        if label.contains("handoff") {
            check_number("handoff cap", value, &caps.handoff.to_string())?;
        } else if label.contains("hard") {
            check_number("hard cap", value, &caps.hard.to_string())?;
        } else {
            check_number("compact window", value, window)?;
        }
    }
    Ok(())
}

fn number(raw: &str) -> Option<u64> {
    let value = raw.replace(['_', ','], "").to_ascii_lowercase();
    let (digits, multiplier) = if let Some(digits) = value.strip_suffix('k') {
        (digits, 1000)
    } else if let Some(digits) = value.strip_suffix('m') {
        (digits, 1_000_000)
    } else {
        (value.as_str(), 1)
    };
    digits.parse::<u64>().ok()?.checked_mul(multiplier)
}

fn check_number(label: &str, found: &str, expected: &str) -> Result<(), String> {
    let found_number = number(found);
    if found == expected || found_number.is_some() && found_number == number(expected) {
        return Ok(());
    }
    let found = found_number.map_or_else(|| found.to_owned(), |n| n.to_string());
    Err(format!("{label} {found}; expected {expected}"))
}
