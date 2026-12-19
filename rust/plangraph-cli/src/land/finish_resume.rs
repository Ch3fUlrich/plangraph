//! Where an earlier `land-train finish` of the same train stopped: a GO row already on the data
//! repository's main, a pushed row branch whose PR did not merge, or keys already closed. A rerun
//! continues from there and never writes a second row or decision id for the train.
use super::{git, keeper, Finish, Host, Landed, BASE};
use crate::land::finish_row::DECISIONS_LOG;
use crate::land::go_statement;
use regex::Regex;
use std::path::Path;

/// How far the GO row of the train got.
pub(super) enum Stage {
    /// No row yet, or the pushed row's D-id was taken on main (`stale`: that D-id and branch):
    /// this run writes the row with a fresh D-id.
    New {
        table_row: String,
        line: String,
        stale: Option<(u64, String)>,
    },
    /// An earlier run pushed the row on `branch` (at `head`); its PR is still to merge.
    Pushed { branch: String, head: String },
    /// The row is on the data repository's main.
    Merged,
}

impl Stage {
    pub(super) fn word(&self) -> String {
        match self {
            Stage::New { stale: None, .. } => "new row".into(),
            Stage::New {
                stale: Some((id, branch)),
                ..
            } => format!("new row: D-{id} of {branch} is taken on {BASE}"),
            Stage::Pushed { branch, .. } => format!("row pushed on {branch}, PR not merged"),
            Stage::Merged => format!("row already on {BASE}"),
        }
    }
}

/// Prefer a literal GO for this project and PR, with mapped rows available for rehearsal.
pub(super) fn find_row(log: &str, pr: u64, landed: &Landed) -> Option<(u64, String)> {
    log.lines()
        .filter_map(|line| {
            let mut cells = line.strip_prefix("| D-")?.split('|').map(str::trim);
            let id = cells.next()?.parse().ok()?;
            let scope = cells.next()?;
            if scope != landed.project && scope != landed.slug {
                return None;
            }
            let cell = cells.next()?;
            let (recorded_pr, recorded_head) =
                go_statement::binding(go_statement::statement(cell)?, &landed.slug)?;
            (recorded_pr == pr && landed.aliases.same(&recorded_head, &landed.head)).then_some((
                id,
                cell,
                recorded_head != landed.head,
            ))
        })
        .min_by_key(|&(_, _, mapped)| mapped)
        .map(|(id, cell, _)| (id, cell.to_owned()))
}

/// The newest `land/d<n>-go-<pr>` branch on the data repository's origin and its commit, with the
/// row it carries for `head`.
pub(super) fn pushed_row(
    host: &mut dyn Host,
    data_repo: &Path,
    pr: u64,
    landed: &Landed,
) -> Result<Option<(u64, String, Stage)>, String> {
    let refs = host.run(git(data_repo, &["ls-remote", "--heads", "origin"]))?;
    let name = Regex::new(&format!(r"^refs/heads/(land/d(\d+)-go-{pr})$")).expect("static regex");
    let newest = refs
        .lines()
        .filter_map(|line| {
            let (sha, reference) = line.split_once('\t')?;
            let found = name.captures(reference.trim())?;
            Some((
                found[2].parse::<u64>().ok()?,
                found[1].to_owned(),
                sha.trim().to_owned(),
            ))
        })
        .max_by_key(|(id, _, _)| *id);
    let Some((_, branch, sha)) = newest else {
        return Ok(None);
    };
    host.run(git(data_repo, &["fetch", "-q", "origin", &branch]))?;
    let log = host.run(git(data_repo, &["show", &format!("{sha}:{DECISIONS_LOG}")]))?;
    let (decision, cell) = find_row(&log, pr, landed).ok_or_else(|| {
        format!(
            "{branch} carries no GO row for #{pr} at {}: remove it or finish by hand",
            landed.head
        )
    })?;
    Ok(Some((decision, cell, Stage::Pushed { branch, head: sha })))
}

/// Whether the decisions log or changelog on main already holds decision `id` (the pushed row
/// itself is not on main, so any holder is another row).
pub(super) fn taken(log: &str, changelog: &str, id: u64) -> bool {
    let row = format!("| D-{id} |");
    let line = format!("- D-{id}:");
    log.lines().any(|l| l.starts_with(&row)) || changelog.lines().any(|l| l.starts_with(&line))
}

/// Whether the deploy-evidence principal sees a key that no longer needs evidence.
pub(super) fn key_done(f: &Finish, host: &mut dyn Host, key: &str) -> Result<bool, String> {
    let shown = host.run(keeper(&f.keeper_l1, &["show", key]))?;
    let state = Regex::new(r"(?m)^state (\w+)").expect("static regex");
    let found = state
        .captures(&shown)
        .ok_or_else(|| format!("keeper show {key}: no state line"))?;
    Ok(matches!(&found[1], "done" | "cancelled"))
}
