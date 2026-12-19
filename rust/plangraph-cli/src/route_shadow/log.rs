//! Summary of the spawner's per-route shadow log (`route-utility-shadow.jsonl`): how often the
//! utility ranking would pick the live first leg, per role, and which routed legs had no `u_core`.
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io::Write, path::Path};

#[derive(Deserialize)]
struct Line {
    role: String,
    live: Vec<String>,
    utility: Vec<String>,
    #[serde(default)]
    unmeasured: Vec<String>,
    top_agrees: Option<bool>,
}

#[derive(Default, Serialize)]
struct Tally {
    routes: usize,
    compared: usize,
    top_agrees: usize,
    top_agree_rate: Option<f64>,
    /// Routes whose utility order differs from the live order at any position.
    reordered: usize,
}

#[derive(Default, Serialize)]
struct Summary {
    #[serde(flatten)]
    all: Tally,
    invalid_lines: usize,
    by_role: BTreeMap<String, Tally>,
    /// Routed legs without `u_core`, with the number of routes that named them.
    unmeasured: BTreeMap<String, usize>,
    /// Live first leg -> utility first leg, for the routes where they differ.
    disagreements: BTreeMap<String, usize>,
}

fn add(tally: &mut Tally, line: &Line) {
    tally.routes += 1;
    if let Some(agrees) = line.top_agrees {
        tally.compared += 1;
        tally.top_agrees += usize::from(agrees);
    }
    tally.reordered += usize::from(line.live != line.utility);
}

fn rate(tally: &mut Tally) {
    tally.top_agree_rate =
        (tally.compared > 0).then(|| tally.top_agrees as f64 / tally.compared as f64);
}

pub(super) fn report(path: &Path, json: bool, out: &mut dyn Write) -> Result<(), String> {
    let text = std::fs::read_to_string(path)
        .map_err(|_| format!("cannot read shadow log {}", path.display()))?;
    let mut summary = Summary::default();
    for raw in text.lines().filter(|line| !line.trim().is_empty()) {
        let Ok(line) = serde_json::from_str::<Line>(raw) else {
            summary.invalid_lines += 1;
            continue;
        };
        add(&mut summary.all, &line);
        add(summary.by_role.entry(line.role.clone()).or_default(), &line);
        for leg in &line.unmeasured {
            *summary.unmeasured.entry(leg.clone()).or_default() += 1;
        }
        if let (Some(false), Some(live), Some(utility)) =
            (line.top_agrees, line.live.first(), line.utility.first())
        {
            *summary
                .disagreements
                .entry(format!("{live} -> {utility}"))
                .or_default() += 1;
        }
    }
    rate(&mut summary.all);
    summary.by_role.values_mut().for_each(rate);
    if json {
        serde_json::to_writer(&mut *out, &summary).map_err(|e| e.to_string())?;
        return writeln!(out).map_err(|e| e.to_string());
    }
    let percent =
        |rate: Option<f64>| rate.map_or_else(|| "—".into(), |r| format!("{:.1}%", 100.0 * r));
    let write = |out: &mut dyn Write, name: &str, t: &Tally| {
        writeln!(
            out,
            "{name}\troutes {}\tsame first leg {} of {} ({})\treordered {}",
            t.routes,
            t.top_agrees,
            t.compared,
            percent(t.top_agree_rate),
            t.reordered
        )
    };
    let io = |e: std::io::Error| e.to_string();
    write(out, "all", &summary.all).map_err(io)?;
    for (role, tally) in &summary.by_role {
        write(out, role, tally).map_err(io)?;
    }
    for (pair, n) in &summary.disagreements {
        writeln!(out, "differs\t{pair}\t{n}").map_err(io)?;
    }
    for (leg, n) in &summary.unmeasured {
        writeln!(out, "unmeasured\t{leg}\t{n}").map_err(io)?;
    }
    if summary.invalid_lines > 0 {
        writeln!(out, "invalid lines\t{}", summary.invalid_lines).map_err(io)?;
    }
    Ok(())
}
