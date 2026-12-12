//! Tree bindings published by the trusted CI status publisher.
use serde_json::Value;
use std::collections::BTreeMap;

/// Run ID to attempt number to the newest status time and success bit.
pub(super) type TestedTree = BTreeMap<u64, BTreeMap<u32, (String, bool)>>;

/// Return the attempts the trusted publisher tied to the supplied tree.
pub(super) fn attempts(statuses: &[Value], tree: &str, publisher: u64) -> TestedTree {
    let mut out: TestedTree = BTreeMap::new();
    // Only the CI publisher's statuses count; a later failure is kept for recovery, success is `true`.
    for s in statuses
        .iter()
        .filter(|s| s["context"] == "ci-full" && s["creator"]["id"].as_u64() == Some(publisher))
    {
        let text = s["description"].as_str().unwrap_or_default();
        let w: Vec<&str> = text.split_whitespace().collect();
        if let ["run", run, "attempt", n, "tree", sha] = w[..] {
            if sha == tree {
                if let (Ok(run), Ok(n)) = (run.parse::<u64>(), n.parse::<u32>()) {
                    // The newest status of an attempt wins (the API lists newest first, `updated_at`
                    // decides when present): an older pending status never replaces a result.
                    let ts = s["updated_at"].as_str().unwrap_or("").to_owned();
                    let ok = s["state"] == "success";
                    match out.entry(run).or_default().entry(n) {
                        std::collections::btree_map::Entry::Vacant(v) => {
                            v.insert((ts, ok));
                        }
                        std::collections::btree_map::Entry::Occupied(mut o) => {
                            // Times decide only when both statuses carry one; otherwise the API's newest-first order stands.
                            if !ts.is_empty() && !o.get().0.is_empty() && ts > o.get().0 {
                                o.insert((ts, ok));
                            }
                        }
                    }
                }
            }
        }
    }
    out
}
