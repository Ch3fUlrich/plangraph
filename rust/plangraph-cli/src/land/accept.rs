//! Bind a train part to a counted review answer and a uniquely owned launcher run.
use super::train::PartIn;
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

pub(crate) const DEFAULT_SINGLE_SEAT: &str = "agy-gemini-4-hydrogen-high";
use crate::router_batch::REQUIRED_LEGS;

/// The first leg of each required review slot (Muse Ember, then SubQ Savant).
#[cfg(test)]
pub(super) const REQUIRED_PAIR: [&str; 2] = [REQUIRED_LEGS[0].0[0], REQUIRED_LEGS[1].0[0]];
const MAX_ANSWER_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Debug)]
pub struct AcceptGate {
    dir: PathBuf,
    single_seat: Vec<String>,
}

impl AcceptGate {
    /// Use the launcher answer directory and the configured exact single-seat leg IDs.
    pub fn new(dir: PathBuf, single_seat: &str) -> Self {
        Self {
            dir,
            single_seat: single_seat
                .split(',')
                .map(|entry| entry.trim().to_ascii_lowercase())
                .filter(|entry| !entry.is_empty())
                .collect(),
        }
    }

    /// Identify the effective acceptance rule independently of the answer directory.
    pub(crate) fn policy_key(&self) -> String {
        let mut single = self.single_seat.clone();
        single.sort_unstable();
        single.dedup();
        format!("{REQUIRED_LEGS:?} {single:?}")
    }
}

#[derive(Debug)]
pub(super) struct Accept {
    leg: String,
    head: String,
}

/// Read the launcher header of an answer, including non-ACCEPT and incomplete answers.
fn header(line: &str) -> Option<(&str, &str, &str)> {
    let entry = line.trim().strip_prefix("[served by ")?.strip_suffix(']')?;
    let (leg, entry) = entry.split_once(" via spawner run ")?;
    let (run, status) = entry.split_once(", status ")?;
    let valid = !leg.is_empty()
        && !leg.chars().any(char::is_whitespace)
        && pg_worker_core::run::record::valid_run_id(run);
    valid.then_some((leg, run, status))
}

/// Read the exact head of an unambiguous, completed review ACCEPT.
pub(super) fn parse(text: &str) -> Option<Accept> {
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    let (leg, _, status) = header(lines.next()?)?;
    let mut heads = Vec::new();
    let mut verdicts = Vec::new();
    let mut files_read = false;
    let mut last = "";
    for line in lines {
        if line.starts_with("[served by ") {
            return None;
        }
        if let Some(head) = line.strip_prefix("HEAD:") {
            heads.push(head.trim().to_ascii_lowercase());
        }
        if let Some(verdict) = line.strip_prefix("VERDICT:") {
            verdicts.push(verdict.trim());
        }
        files_read |= line.starts_with("FILES READ:");
        last = line;
    }
    let [head] = heads.as_slice() else {
        return None;
    };
    (status == "completed"
        && files_read
        && last == "VERDICT: ACCEPT"
        && verdicts == ["ACCEPT"]
        && super::chain::full_sha(head))
    .then(|| Accept {
        leg: leg.to_ascii_lowercase(),
        head: head.clone(),
    })
}

/// Return the text of one regular answer or skip a directory. Inspection failures refuse the gate.
fn read_answer(path: &Path) -> Result<Option<String>, String> {
    let error = |why: &dyn std::fmt::Display| format!("review answer {}: {why}", path.display());
    let meta = std::fs::symlink_metadata(path).map_err(|e| error(&e))?;
    if meta.is_dir() {
        return Ok(None);
    }
    if !meta.is_file() || meta.len() > MAX_ANSWER_BYTES {
        return Err(error(&"expected a regular answer of at most 1 MiB"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o444 == 0 {
            return Err(error(&"answer has no read permission"));
        }
    }
    let mut text = String::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(MAX_ANSWER_BYTES + 1).read_to_string(&mut text))
        .map_err(|e| error(&e))?;
    if text.len() as u64 > MAX_ANSWER_BYTES {
        return Err(error(&"answer exceeds 1 MiB"));
    }
    Ok(Some(text))
}

type Owners = BTreeMap<String, Vec<(PathBuf, Option<Accept>)>>;
type Accepted<'a> = BTreeMap<&'a str, (&'a PathBuf, &'a Accept)>;

/// Read every answer once and record the first launcher header as the owner of its run.
fn accepts(dir: &Path) -> Result<Owners, String> {
    let mut owners = Owners::new();
    let listing =
        std::fs::read_dir(dir).map_err(|e| format!("review directory {}: {e}", dir.display()))?;
    for entry in listing {
        let path = entry
            .map_err(|e| format!("review directory {}: {e}", dir.display()))?
            .path();
        if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(".joined.json"))
        {
            continue;
        }
        let Some(text) = read_answer(&path)? else {
            continue;
        };
        if let Some((_, run, _)) = text
            .lines()
            .find(|line| !line.trim().is_empty())
            .and_then(header)
        {
            owners
                .entry(run.to_owned())
                .or_default()
                .push((path, parse(&text)));
        }
    }
    Ok(owners)
}

fn joined_answers(dir: &Path) -> Result<(Owners, std::collections::BTreeSet<String>), String> {
    use pg_worker_core::review_split::{validate_review_join, SeatVerdict};
    let mut joined = Owners::new();
    let mut partial = std::collections::BTreeSet::new();
    for entry in std::fs::read_dir(dir).map_err(|error| error.to_string())? {
        let path = entry.map_err(|error| error.to_string())?.path();
        if !path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(".joined.json"))
        {
            continue;
        }
        let receipt = crate::review_join::read_approval(&path)?;
        let head = receipt["manifest"]["head"]
            .as_str()
            .ok_or("joined review lacks a head")?;
        let anchor = receipt["receipt_run_id"]
            .as_str()
            .ok_or("joined review lacks an anchor")?;
        let seats = receipt["seats"]
            .as_array()
            .ok_or("joined review lacks witnesses")?;
        partial.extend(
            seats
                .iter()
                .filter_map(|seat| seat["run_id"].as_str().map(str::to_owned)),
        );
        if !seats.iter().any(|seat| seat["run_id"] == anchor)
            || validate_review_join(&receipt, head, &[])? != SeatVerdict::Pass
        {
            continue;
        }
        joined.entry(anchor.into()).or_default().push((
            path,
            Some(Accept {
                leg: "joined".into(),
                head: head.into(),
            }),
        ));
    }
    Ok((joined, partial))
}

/// Every answer under `dir`: launcher-owned ACCEPTs, with joined review receipts replacing the
/// partial seats they cover.
fn all_answers(dir: &Path) -> Result<Owners, String> {
    let (joined, partial) = joined_answers(dir)?;
    let mut owners = accepts(dir)?;
    owners.retain(|id, _| !partial.contains(id));
    owners.extend(joined);
    Ok(owners)
}

/// Keep only ACCEPT answers with a unique run owner.
fn unique(owners: &Owners) -> Accepted<'_> {
    owners
        .iter()
        .filter_map(|(run, owners)| match owners.as_slice() {
            [(path, Some(answer))] => Some((run.as_str(), (path, answer))),
            _ => None,
        })
        .collect()
}

/// Count either an allowed single seat or an answer from the complete current seat pair.
fn counts(gate: &AcceptGate, accepted: &Accepted<'_>, answer: &Accept) -> bool {
    answer.leg == "joined"
        || gate.single_seat.contains(&answer.leg)
        || (REQUIRED_LEGS
            .iter()
            .any(|(legs, _)| legs.contains(&answer.leg.as_str()))
            && REQUIRED_LEGS.iter().all(|(legs, _)| {
                accepted
                    .values()
                    .filter(|(_, review)| {
                        review.head == answer.head && legs.contains(&review.leg.as_str())
                    })
                    .count()
                    == 1
            }))
}

/// Identify heads with available historical receipts for which every observed ACCEPT has stopped counting.
pub(crate) fn uncounted_heads(
    gate: &AcceptGate,
    receipts: impl Iterator<Item = (String, Vec<String>)>,
) -> Result<std::collections::BTreeSet<String>, String> {
    let owners = all_answers(&gate.dir)?;
    let accepted = unique(&owners);
    Ok(receipts
        .filter_map(|(head, runs)| {
            let observed = runs.iter().any(|run| {
                accepted
                    .get(run.as_str())
                    .is_some_and(|(_, answer)| answer.head == head)
            });
            let counted = accepted
                .values()
                .any(|(_, answer)| answer.head == head && counts(gate, &accepted, answer));
            (observed && !counted).then_some(head)
        })
        .collect())
}

/// List the counted ACCEPT for each part or name the part, head and run that could not be verified.
pub(super) fn require(gate: &AcceptGate, parts: &[PartIn]) -> Result<Vec<String>, String> {
    let owners = all_answers(&gate.dir)?;
    let accepted = unique(&owners);
    let mut lines = Vec::new();
    for part in parts {
        let found = accepted
            .get(part.receipt.run_id.as_str())
            .filter(|(_, answer)| answer.head == part.head);
        if let Some((path, answer)) = found {
            if counts(gate, &accepted, answer) {
                let file = path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .escape_default()
                    .to_string();
                lines.push(format!(
                    "accept #{} head {} run {} file {file}",
                    part.pr, part.head, part.receipt.run_id
                ));
                continue;
            }
        }
        let seen = accepted
            .iter()
            .map(|(run, (path, answer))| format!("{} on {} run {run}", path.display(), answer.head))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "accept: part #{} head {} has no counted ACCEPT for run {} in {} (unique ACCEPTs: {})",
            part.pr,
            part.head,
            part.receipt.run_id,
            gate.dir.display(),
            if seen.is_empty() { "none" } else { &seen }
        ));
    }
    Ok(lines)
}

/// Retain only parts tied to a counted answer at the original writer head.
pub(super) fn counted_parts(
    gate: &AcceptGate,
    parts: &[PartIn],
) -> Result<std::collections::BTreeSet<u64>, String> {
    let owners = accepts(&gate.dir)?;
    let accepted = unique(&owners);
    Ok(parts
        .iter()
        .filter(|part| {
            accepted
                .get(part.receipt.run_id.as_str())
                .is_some_and(|(_, answer)| {
                    answer.head == part.head && counts(gate, &accepted, answer)
                })
        })
        .map(|part| part.pr)
        .collect())
}
