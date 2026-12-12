//! Bounded-depth traversal of the commit-pinned SCIP call graph.
use super::{git, load_index, Location, NavResult, Pin, ScipSymbol, Symbol};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

#[derive(Debug, Serialize)]
struct Connection<'a> {
    distance: usize,
    caller: &'a Symbol,
    site: &'a Location,
    callee: &'a Symbol,
}

#[derive(Debug, Serialize)]
pub struct Connections {
    pub head: String,
    pub rows: Vec<serde_json::Value>,
}

/// Find two incoming levels and one outgoing level from each scoped SCIP-covered path.
pub fn connected(cwd: &Path, paths: &[String], pin: &Pin) -> NavResult<Connections> {
    let root = git::root(cwd)?;
    let head = git::resolve(&root, &pin.commit)?;
    let index = load_index(&root, &pin.index_identity, &head)?;
    let uncovered: Vec<_> = paths
        .iter()
        .filter(|path| !index.scip_covered_files.contains(*path))
        .collect();
    if !uncovered.is_empty() {
        return Err(format!("SCIP coverage missing for {uncovered:?} at {head}").into());
    }

    let scoped: BTreeSet<_> = paths.iter().map(String::as_str).collect();
    let roots: BTreeSet<_> = index
        .symbols
        .iter()
        .enumerate()
        .filter(|(_, symbol)| scoped.contains(symbol.location.path.as_str()))
        .map(|(id, _)| id)
        .collect();
    let mut targets: BTreeMap<&ScipSymbol, Vec<usize>> = BTreeMap::new();
    for definition in &index.semantic.definitions {
        if let Some(id) = definition.syntax_symbol {
            targets.entry(&definition.symbol).or_default().push(id);
        }
    }

    let mut incoming: BTreeMap<usize, Vec<(usize, &Location)>> = BTreeMap::new();
    let mut rows = Vec::new();
    let row = |kind, distance, caller, site, callee| {
        serde_json::json!({"kind":kind, "connection":Connection {
            distance, caller: &index.symbols[caller], site, callee: &index.symbols[callee],
        }})
    };
    for reference in index
        .semantic
        .references
        .iter()
        .filter(|reference| reference.is_call)
    {
        let Some(caller) = reference.caller else {
            continue;
        };
        for &callee in targets.get(&reference.target).into_iter().flatten() {
            incoming
                .entry(callee)
                .or_default()
                .push((caller, &reference.location));
            if roots.contains(&caller) {
                rows.push(row("callee", 1, caller, &reference.location, callee));
            }
        }
    }

    let mut seen = roots.clone();
    let mut frontier = roots;
    for distance in 1..=2 {
        let mut next = BTreeSet::new();
        for callee in frontier {
            for &(caller, site) in incoming.get(&callee).into_iter().flatten() {
                rows.push(row("caller", distance, caller, site, callee));
                if seen.insert(caller) {
                    next.insert(caller);
                }
            }
        }
        frontier = next;
    }
    Ok(Connections { head, rows })
}
