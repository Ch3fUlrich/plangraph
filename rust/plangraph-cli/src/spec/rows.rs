//! Validate row identities and links in the canonical Markdown spec format.

use std::collections::{BTreeMap, BTreeSet};

/// Read entry point, acceptance and check rows, then prove the coverage links.
pub(super) fn validate(spec: &str) -> Result<BTreeSet<&str>, String> {
    let mut ids = BTreeMap::new();
    let mut acceptances = BTreeMap::new();
    let mut tests = BTreeMap::new();
    for (index, line) in spec.lines().enumerate() {
        let line_no = index + 1;
        if let Some(row) = line.trim_start().strip_prefix('|') {
            let id = row.split('|').next().unwrap_or_default().trim();
            if matches!(row_kind(id), Some(b'B' | b'I' | b'S')) {
                let malformed = || format!("{id}: malformed acceptance row at line {line_no}");
                let row = row.trim_end().strip_suffix('|').ok_or_else(malformed)?;
                let cells: Vec<_> = row.split('|').map(str::trim).collect();
                let [_, entry, observable, evidence] = cells.as_slice() else {
                    return Err(malformed());
                };
                insert(&mut ids, id, line_no)?;
                if observable.is_empty() {
                    return Err(format!("{id}: missing observable result"));
                }
                acceptances.insert(id, (*entry, *evidence));
            }
        }
        if let Some((id, rest)) = line
            .strip_prefix("- ")
            .and_then(|line| line.split_once(". "))
        {
            if let Some(kind) = row_kind(id) {
                insert(&mut ids, id, line_no)?;
                if rest.trim().is_empty() {
                    return Err(format!("{id}: missing row content"));
                }
                if kind == b'X' {
                    tests.insert(id, test(id, rest)?);
                }
            }
        }
    }
    if acceptances.is_empty() {
        return Err("Acceptance: missing B, I or S row".into());
    }
    let mut covered = BTreeSet::new();
    for (id, (entry, evidence)) in acceptances {
        let entries: BTreeSet<_> = entry.split_whitespace().collect();
        if entries.is_empty() {
            return Err(format!("{id}: missing entry point"));
        }
        for entry in &entries {
            link(&ids, id, entry, b'E')?;
        }
        if evidence.is_empty() {
            return Err(format!("{id}: uncovered pair {id}/{entry}"));
        }
        let mut checked_entries = BTreeSet::new();
        for clause in evidence.split("<br>").map(str::trim) {
            if let Some(judged) = clause.strip_prefix("judged") {
                let (scope, criteria) = judged
                    .split_once(':')
                    .ok_or_else(|| format!("{id}: malformed judged criterion"))?;
                let parts: Vec<_> = criteria.split(" / ").map(str::trim).collect();
                if parts.len() != 3 || parts.contains(&"") {
                    return Err(format!(
                        "{id}: judged criterion needs a reason, pass condition and evidence"
                    ));
                }
                if scope.trim().is_empty() {
                    checked_entries.extend(&entries);
                } else if let Some(entry) = entries.get(scope.trim()) {
                    checked_entries.insert(*entry);
                } else {
                    return Err(format!("{id}: dangling judged entry {}", scope.trim()));
                }
                continue;
            }
            for check in clause.split_whitespace() {
                let check = check.trim_end_matches(',');
                link(&ids, id, check, b'X')?;
                let Some((test_entry, _)) = tests
                    .get(check)
                    .filter(|(test_entry, row)| entries.contains(test_entry) && *row == id)
                else {
                    return Err(format!("{id}: uncovered pair {id}/{entry}: {check} has a mismatched entry or acceptance link"));
                };
                checked_entries.insert(*test_entry);
                covered.insert(check);
            }
        }
        if let Some(entry) = entries.difference(&checked_entries).next() {
            return Err(format!("{id}: uncovered pair {id}/{entry}"));
        }
    }
    for (id, (entry, accepted)) in tests {
        link(&ids, id, entry, b'E')?;
        if !covered.contains(id) {
            return Err(format!(
                "{id}: dangling acceptance link {accepted} or missing backlink"
            ));
        }
    }
    for line in spec.lines() {
        if let Some((id, refs)) = line
            .strip_prefix("- ")
            .and_then(|line| line.split_once(". Serves "))
        {
            if row_kind(id) == Some(b'R') {
                let references = refs.split_once(". ").map_or(refs, |(links, _)| links);
                for target in references.split(',').map(str::trim) {
                    if !matches!(row_kind(target), Some(b'B' | b'I' | b'S'))
                        || !ids.contains_key(target)
                    {
                        return Err(format!("{id}: dangling acceptance link {target}"));
                    }
                }
            }
        }
    }
    Ok(ids.into_keys().collect())
}

/// Recognize a stable spec row ID.
fn row_kind(id: &str) -> Option<u8> {
    let (kind, suffix) = id.as_bytes().split_first()?;
    (b"DBISEXRN".contains(kind)
        && suffix
            .first()
            .is_some_and(|byte| (b'1'..=b'9').contains(byte))
        && suffix.iter().all(u8::is_ascii_digit))
    .then_some(*kind)
}

/// Add one row ID, refusing duplicates across all row types.
fn insert<'a>(ids: &mut BTreeMap<&'a str, usize>, id: &'a str, line: usize) -> Result<(), String> {
    if let Some(previous) = ids.insert(id, line) {
        return Err(format!(
            "{id}: duplicate row at lines {previous} and {line}"
        ));
    }
    Ok(())
}

/// Check that a named edge targets an existing row of the expected kind.
fn link(ids: &BTreeMap<&str, usize>, row: &str, target: &str, kind: u8) -> Result<(), String> {
    if row_kind(target) != Some(kind) || !ids.contains_key(target) {
        return Err(format!("{row}: dangling link {target}"));
    }
    Ok(())
}

/// Parse one check's entry point, change marker, test identity and acceptance backlink.
fn test<'a>(id: &str, rest: &'a str) -> Result<(&'a str, &'a str), String> {
    let (entry, rest) = rest
        .split_once(", ")
        .ok_or_else(|| format!("{id}: expected one entry and a change marker"))?;
    let (status, rest) = rest
        .split_once(". ")
        .ok_or_else(|| format!("{id}: missing check identity"))?;
    if !matches!(status, "changed" | "preserved") {
        return Err(format!("{id}: expected changed or preserved"));
    }
    let (identity, backlink) = rest
        .split_once(". Asserts ")
        .ok_or_else(|| format!("{id}: missing test or acceptance link"))?;
    if !valid_test(identity) {
        return Err(format!("{id}: malformed test id {identity}"));
    }
    let (acceptance, _) = backlink
        .split_once("'s ")
        .ok_or_else(|| format!("{id}: missing acceptance row ID"))?;
    if !matches!(row_kind(acceptance), Some(b'B' | b'I' | b'S')) {
        return Err(format!("{id}: malformed acceptance link {acceptance}"));
    }
    Ok((entry, acceptance))
}

/// Require an exact pytest node or a Cargo target and test path.
pub(super) fn valid_test(identity: &str) -> bool {
    let ident = |part: &str| {
        !part.is_empty()
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
    };
    if let Some(node) = identity.strip_prefix("pytest ") {
        let Some((path, node)) = node.split_once("::") else {
            return false;
        };
        let (name, parameter) = node
            .split_once('[')
            .map_or((node, None), |(name, param)| (name, Some(param)));
        return path.ends_with(".py")
            && super::relative_path(path)
            && name.split("::").all(ident)
            && parameter.is_none_or(|part| part.ends_with(']') && part.len() > 1);
    }
    identity
        .strip_prefix("cargo target ")
        .is_some_and(|test| test.contains("::") && test.split("::").all(ident))
}

/// A valid covered row cannot hide a malformed acceptance row.
#[cfg(test)]
#[test]
fn beta_regression_malformed_acceptance_row() {
    let valid = "- E1. Run the command\n| B1 | E1 | works | judged: reason / pass / proof |\n";
    for row in [
        "| B2 | E1 | second | ",
        "| I2 | E1 | one | two | |",
        "|S2|E1|output|",
    ] {
        let error = validate(&format!("{valid}{row}")).unwrap_err();
        assert!(error.contains("malformed acceptance row"), "{error}");
    }
}
