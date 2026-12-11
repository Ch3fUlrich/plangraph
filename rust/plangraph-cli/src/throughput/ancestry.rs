//! Recorded landing ancestry from a single parent-before-child walk of the selected main ref.
use super::database::Landing;
use std::collections::{HashMap, HashSet};

/// Parents and the latest topological landing ancestor for each recorded landing on main.
pub(super) struct Location<'a> {
    pub(super) parents: Vec<String>,
    pub(super) earlier: Option<&'a str>,
}

/// Index landings in topological order, ignoring dates and off-ref rows. When
/// two candidate landing ancestors are incomparable, the walk breaks the tie.
pub(super) fn locations<'a>(
    history: &str,
    landings: &'a [Landing],
) -> HashMap<&'a str, Location<'a>> {
    let recorded: HashSet<&str> = landings
        .iter()
        .map(|landing| landing.sha.as_str())
        .collect();
    let mut newest = HashMap::<&str, (usize, &str)>::new();
    let mut locations = HashMap::new();
    for (rank, line) in history.lines().enumerate() {
        let mut fields = line.split_whitespace();
        let Some(sha) = fields.next() else { continue };
        let parents: Vec<_> = fields.collect();
        let earlier = parents
            .iter()
            .filter_map(|parent| newest.get(parent))
            .max()
            .copied();
        let latest = if let Some(&record) = recorded.get(sha) {
            locations.insert(
                record,
                Location {
                    parents: parents.iter().map(|parent| (*parent).into()).collect(),
                    earlier: earlier.map(|(_, sha)| sha),
                },
            );
            Some((rank, record))
        } else {
            earlier
        };
        if let Some(latest) = latest {
            newest.insert(sha, latest);
        }
    }
    locations
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn topology_finds_a_landing_reachable_through_a_merge_parent() {
        let landing = |sha: &str, at| Landing {
            sha: sha.into(),
            at,
            parts: Some(1),
            mode: None,
        };
        let rows = [
            landing("old", 30),
            landing("merged", 20),
            landing("tip", 10),
            landing("outside", 5),
        ];
        let locations = locations(
            "old\nfirst old\nmerged old\njoin first merged\ntip join\n",
            &rows,
        );
        assert_eq!(locations["tip"].earlier, Some("merged"));
        assert_eq!(locations["merged"].earlier, Some("old"));
        assert!(!locations.contains_key("outside"));
    }
}
