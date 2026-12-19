//! Offline snapshots use the same ancestry policy as the live push hook.
use super::{ancestry::Git, valid_oid};
use std::{collections::BTreeSet, path::Path};

/// Read a BOM-tolerant snapshot and ensure every entry names a local commit.
fn read(git: &Git<'_>, path: &str, label: &str) -> Result<BTreeSet<String>, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("cannot read {label} file {path}: {error}"))?;
    let mut heads = BTreeSet::new();
    for (index, raw) in text.trim_start_matches('\u{feff}').lines().enumerate() {
        let sha = raw.trim().to_ascii_lowercase();
        if sha.is_empty() {
            continue;
        }
        let where_at = format!("{label} file {path}:{}", index + 1);
        if !valid_oid(&sha) {
            return Err(format!("{where_at}: not a 40-hex sha"));
        }
        if !git
            .run(&["cat-file", "-e", &format!("{sha}^{{commit}}")])
            .is_ok_and(|out| out.status.success())
        {
            return Err(format!(
                "git cat-file failed; {where_at}: not a local commit; fetch open PR heads first"
            ));
        }
        heads.insert(sha);
    }
    Ok(heads)
}

/// Check a supplied snapshot without any forge calls.
pub(super) fn run(args: &[String]) -> i32 {
    let result = (|| -> Result<i32, String> {
        let [base, head, open, folded, cwd] = args else {
            return Err("expected BASE HEAD OPEN_HEADS FOLDED_HEADS CWD".into());
        };
        if !valid_oid(base) || !valid_oid(head) {
            return Err("invalid open PR check range".into());
        }
        let git = Git((!cwd.is_empty()).then(|| Path::new(cwd)));
        let open = read(&git, open, "open-heads")?;
        let folded = if folded.is_empty() {
            BTreeSet::new()
        } else {
            read(&git, folded, "folded-heads")?
        };
        // The snapshot contract diagnoses unknown heads as ancestry probe failures.
        if let Some(open_head) = open.first() {
            git.contains(open_head, head)?;
        }
        git.check(
            head,
            &git.pending(head, base, None)?,
            &open.iter().map(String::as_str).collect(),
            &folded.iter().map(String::as_str).collect(),
            false,
            |line| println!("{line}"),
        )
        .map_err(str::to_owned)
    })();
    match result {
        Ok(code) => code,
        Err(reason) => {
            eprintln!("ci-commit-gate: {reason}");
            2
        }
    }
}
