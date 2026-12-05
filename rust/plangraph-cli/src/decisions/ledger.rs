//! Insert rows into the decisions log: newest first, right under the table header, each row
//! scrubbed for the public scan and its D-id unused so far.
use super::scrub::{scrub, Rules};

/// The D-id of a log row (`| D-123 | ...`), if the line is one.
pub fn row_id(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("| ")?;
    let id = rest.split(" |").next()?.trim();
    let digits = id.strip_prefix("D-")?;
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())).then_some(id)
}

/// `log` with `rows` inserted under the first table separator, in the order given. Refuses a
/// line that is not a D-row, a D-id the log already holds and a log without a table; one
/// decision may span several new rows (a grant row per lane). Returns the new text and the
/// D-ids whose rows the scrubber changed.
pub fn insert_rows(log: &str, rows: &str) -> Result<(String, Vec<String>), String> {
    let rules = Rules::check();
    let mut new_rows = Vec::new();
    let mut changed = Vec::new();
    for row in rows.lines().filter(|l| !l.trim().is_empty()) {
        let id = row_id(row).ok_or_else(|| format!("not a decisions row: {}", short(row)))?;
        if log.lines().any(|l| row_id(l) == Some(id)) {
            return Err(format!("{id} is already in the decisions log"));
        }
        let clean = scrub(row, &rules);
        if clean != row && !changed.iter().any(|c| c == id) {
            changed.push(id.to_owned());
        }
        new_rows.push(clean);
    }
    if new_rows.is_empty() {
        return Err("no rows to insert".into());
    }
    let mut out = String::with_capacity(log.len() + rows.len());
    let mut inserted = false;
    let mut previous_header = false;
    for line in log.split_inclusive('\n') {
        out.push_str(line);
        let bare = line.trim_end();
        if !inserted && previous_header && bare.starts_with("|---") {
            for row in &new_rows {
                out.push_str(row);
                out.push('\n');
            }
            inserted = true;
        }
        previous_header = bare.to_ascii_lowercase().starts_with("| id |");
    }
    if !inserted {
        return Err("the decisions log has no `| id |` table".into());
    }
    Ok((out, changed))
}

fn short(line: &str) -> String {
    line.chars().take(40).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOG: &str = "# Log\n\n| id | project | decision | by | why |\n|---|---|---|---|---|\n| D-2 | p | old | router | x |\n";

    #[test]
    fn rows_go_under_the_header_newest_first() {
        let (out, changed) = insert_rows(
            LOG,
            "| D-4 | p | four | router | y |\n| D-3 | p | three | router | z |\n",
        )
        .unwrap();
        assert!(changed.is_empty());
        let rows: Vec<_> = out.lines().filter_map(row_id).collect();
        assert_eq!(rows, ["D-4", "D-3", "D-2"]);
    }

    #[test]
    fn rows_are_scrubbed_and_reported() {
        let (out, changed) = insert_rows(
            LOG,
            &format!("| D-3 | p | GO from 10.1.2{} | router | z |", ".3"),
        )
        .unwrap();
        assert!(
            out.contains("| D-3 | p | GO from <ip> | router | z |\n"),
            "{out}"
        );
        assert_eq!(changed, ["D-3"]);
    }

    #[test]
    fn refusals_name_the_problem() {
        assert!(insert_rows(LOG, "| D-2 | p | again | router | x |")
            .unwrap_err()
            .contains("D-2"));
        let (two, _) =
            insert_rows(LOG, "| D-5 | a | b | c | d |\n| D-5 | a | e | c | d |").unwrap();
        assert_eq!(two.lines().filter(|l| row_id(l) == Some("D-5")).count(), 2);
        assert!(insert_rows(LOG, "GO without an id")
            .unwrap_err()
            .contains("not a decisions row"));
        assert!(insert_rows("# empty\n", "| D-9 | a | b | c | d |")
            .unwrap_err()
            .contains("table"));
        assert!(insert_rows(LOG, "\n").is_err());
    }
}
