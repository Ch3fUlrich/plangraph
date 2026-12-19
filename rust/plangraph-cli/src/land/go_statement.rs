//! What the keeper-schema evidence reads from a GO statement: the head-bound `MIGRATION` field.
//!
//! Both readers (this one and `merge_batch_land.require_migration_go`) take the same grammar: the
//! statement names one pull request and one full `GO-HEAD`, and its `;`-separated fields after the first
//! hold exactly one `MIGRATION <version>`, written as the plain decimal number and nothing else.
use crate::keeper_commit_map::Aliases;
use regex::Regex;
use std::{
    io::{self, Read, Write},
    sync::LazyLock,
};

/// Extract the single GO from a decision cell, including dated and numbered rulings.
pub(super) fn statement(cell: &str) -> Option<&str> {
    ruling(cell).1
}

/// Return the accepted timestamp prefix and selected GO ruling.
pub(super) fn ruling(cell: &str) -> (Option<&str>, Option<&str>) {
    static DATE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^\(~?(?:[01][0-9]|2[0-3]):[0-5][0-9x]Z(?:, date -u)?\)\s+").unwrap()
    });
    static RULINGS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^RULINGS\b").unwrap());
    static RULING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\(\d{1,2}\)").unwrap());
    let go = |text: &str| {
        text.strip_prefix("GO")
            .is_some_and(|rest| rest.chars().next().is_none_or(char::is_whitespace))
    };
    let (prefix, text) = DATE.find(cell).map_or((None, cell), |prefix| {
        (Some(prefix.as_str().trim_end()), &cell[prefix.end()..])
    });
    if go(text) {
        return (prefix, Some(text));
    }
    if !RULINGS.is_match(text) {
        return (prefix, None);
    }
    let marks: Vec<_> = RULING
        .find_iter(text)
        .filter(|mark| {
            text[..mark.start()]
                .chars()
                .next_back()
                .is_none_or(char::is_whitespace)
                && text[mark.end()..]
                    .chars()
                    .next()
                    .is_some_and(char::is_whitespace)
        })
        .collect();
    let mut statements = marks.iter().enumerate().filter_map(|(i, mark)| {
        let end = marks.get(i + 1).map_or(text.len(), |next| next.start());
        let statement = text[mark.end()..end].trim();
        go(statement).then_some(statement)
    });
    let selected = statements.next();
    (prefix, selected.filter(|_| statements.next().is_none()))
}

/// Read a UTF-8 decision cell or decisions document on stdin and emit JSON.
pub fn run_cli(args: &[String]) -> i32 {
    let document = args == ["--document"];
    if !document && !args.is_empty() && args != ["--json"] {
        eprintln!("usage: plangraph go-statement [--json | --document] < stdin");
        return 2;
    }
    let result = (|| -> Result<(), Box<dyn std::error::Error>> {
        let mut cell = String::new();
        io::stdin().lock().read_to_string(&mut cell)?;
        let mut output = io::stdout().lock();
        if document {
            serde_json::to_writer(&mut output, &super::go_document::rows(&cell))?;
        } else {
            serde_json::to_writer(&mut output, &statement(&cell))?;
        }
        writeln!(output)?;
        Ok(())
    })();
    if let Err(error) = result {
        eprintln!("plangraph go-statement: {error}");
        return 1;
    }
    0
}

/// `(pr, head)` named by a GO statement (`GO owner/name PR #9 ... GO-HEAD <40 hex>` or `GO #9 ...`), as
/// the keeper's GO binding reads it; `None` when it names no PR or not exactly one full head.
pub fn binding(statement: &str, repo: &str) -> Option<(u64, String)> {
    let project = repo.rsplit('/').next().unwrap_or(repo);
    let (owner, pr) = pull_request(statement)?;
    if owner.is_some_and(|name| name != repo && name != project) {
        return None;
    }
    Some((pr, full_head(statement)?))
}

/// Extract a leading PR number and its optional repository qualifier.
pub(super) fn pull_request(statement: &str) -> Option<(Option<&str>, u64)> {
    static PR: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^GO\s+(?:([^\s#`]\S*)\s+PR\s+(?:#|`#)?|(?:`#|#))([0-9]+)`?(?:$|[\s,;:.])")
            .unwrap()
    });
    let found = PR.captures(statement)?;
    let end = found.get(2)?.end();
    let end = end + usize::from(statement[end..].starts_with('`'));
    if !statement[..end].matches('`').count().is_multiple_of(2) {
        return None;
    }
    Some((
        found.get(1).map(|name| name.as_str()),
        found[2].parse().ok()?,
    ))
}

/// Extract the unique full GO-HEAD, independently of the PR syntax.
pub(super) fn full_head(statement: &str) -> Option<String> {
    static TOKEN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"GO-HEAD\s+`?([0-9a-fA-F]{40})").unwrap());
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let mut heads = TOKEN
        .captures_iter(statement)
        .filter(|c| {
            let (all, hex) = (c.get(0).unwrap(), c.get(1).unwrap());
            let before = statement[..all.start()].chars().next_back();
            let after = statement[hex.end()..].chars().next();
            !before.is_some_and(|b| word(b) || b == '-') && !after.is_some_and(word)
        })
        .map(|c| c[1].to_lowercase());
    let head = heads.next()?;
    heads.next().is_none().then_some(head)
}

/// The version of the one `MIGRATION <version>` field after the first `;` of `statement`; `None` when there
/// is no such field (a field of another name, `MIGRATION-NOTE staged`, is ignored). A second field, or a
/// value that is not the plain decimal of a positive number (`+3`, `03`, two spaces), is an error.
pub fn migration_field(statement: &str) -> Result<Option<u32>, String> {
    let fields: Vec<&str> = statement
        .split(';')
        .skip(1)
        .map(str::trim)
        .filter(|f| f.starts_with("MIGRATION "))
        .collect();
    match fields.as_slice() {
        [] => Ok(None),
        [one] => {
            let value = one.strip_prefix("MIGRATION ").unwrap_or("");
            let plain = !value.is_empty()
                && !value.starts_with('0')
                && value.bytes().all(|b| b.is_ascii_digit());
            value
                .parse::<u32>()
                .ok()
                .filter(|_| plain)
                .map(Some)
                .ok_or_else(|| format!("malformed field {one:?}"))
        }
        _ => Err("the GO statement has more than one MIGRATION field".into()),
    }
}

/// Extract the migration for this pull request and canonical head.
pub fn migration_for(
    statement: &str,
    repo: &str,
    pr: u64,
    head: &str,
    aliases: &Aliases,
) -> Result<Option<u32>, String> {
    match binding(statement, repo) {
        Some((n, h)) if n == pr && aliases.same(&h, &head.to_ascii_lowercase()) => {
            migration_field(statement)
        }
        Some((n, h)) => Err(format!(
            "the GO statement is for #{n} at {h}, not #{pr} at {head}"
        )),
        None => Err("the GO statement names no single pull request and full GO-HEAD".into()),
    }
}
