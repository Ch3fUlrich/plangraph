//! Bind a train part to a counted review answer and a uniquely owned launcher run.
use super::{accept_policy::SingleSeats, train::PartIn};
use crate::router_batch::REQUIRED_LEGS;
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

#[cfg(test)]
pub(crate) const DEFAULT_SINGLE_SEAT: &str = "agy-gemini-4-hydrogen-high";
/// The first leg of each required review slot (Muse Ember, then SubQ Savant).
#[cfg(test)]
pub(super) const REQUIRED_PAIR: [&str; 2] = [REQUIRED_LEGS[0].0[0], REQUIRED_LEGS[1].0[0]];
const MAX_ANSWER_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Debug)]
pub struct AcceptGate {
    dir: PathBuf,
    single_seat: SingleSeats,
    writer_checks_only: BTreeMap<String, (String, String)>,
}

impl AcceptGate {
    /// Use the launcher answer directory and the configured exact single-seat leg IDs.
    pub fn new(dir: PathBuf, single_seat: &str) -> Self {
        Self {
            dir,
            single_seat: SingleSeats::exact(single_seat, "override"),
            writer_checks_only: BTreeMap::new(),
        }
    }

    /// Use the route policy unless an operator supplies explicit single-seat legs.
    pub(crate) fn configured(dir: PathBuf, seats: Option<&str>) -> Result<Self, String> {
        match seats {
            Some(seats) => Ok(Self::new(dir, seats)),
            None => Ok(Self {
                dir,
                single_seat: SingleSeats::configured()?,
                writer_checks_only: BTreeMap::new(),
            }),
        }
    }

    /// Identify the effective acceptance rule independently of the answer directory.
    pub(crate) fn policy_key(&self) -> String {
        format!("{REQUIRED_LEGS:?} {}", self.single_seat.key())
    }

    /// Admit exact writer receipts from the local launcher records after an empty review route.
    pub(super) fn with_native_batches(
        mut self,
        batches: &super::own_replay::NativeBatches,
    ) -> Self {
        self.writer_checks_only = batches
            .accepted
            .iter()
            .filter_map(|(head, batch)| {
                batch.checked_at?;
                Some((head.clone(), (batch.writer.clone()?, batch.base.clone())))
            })
            .collect();
        self
    }

    /// Require a review at the point where a candidate can move to beta or main.
    pub(super) fn for_promotion(&self) -> Self {
        Self {
            writer_checks_only: BTreeMap::new(),
            ..self.clone()
        }
    }

    /// Check the writer, source range and head stored together by landing intake.
    fn checks_only(&self, part: &PartIn) -> bool {
        self.writer_checks_only
            .get(&part.head)
            .is_some_and(|(writer, base)| {
                part.receipt.head == part.head
                    && &part.receipt.run_id == writer
                    && part.receipt.writer_run_id.as_ref() == Some(writer)
                    && part.own_base.as_ref() == Some(base)
            })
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

/// Read validated joins and identify the partial answers those joins replace.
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
        let Ok(receipt) = crate::review_join::read_approval(&path) else {
            continue;
        };
        let (Some(head), Some(anchor), Some(seats)) = (
            receipt["manifest"]["head"].as_str(),
            receipt["receipt_run_id"].as_str(),
            receipt["seats"].as_array(),
        ) else {
            continue;
        };
        if !seats.iter().any(|seat| seat["run_id"] == anchor)
            || validate_review_join(&receipt, head, &[]) != Ok(SeatVerdict::Pass)
        {
            continue;
        }
        partial.extend(
            seats
                .iter()
                .filter_map(|seat| seat["run_id"].as_str().map(str::to_owned)),
        );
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

/// Identify the rule that counts the exact review run.
fn counting_rule<'a>(
    gate: &'a AcceptGate,
    accepted: &Accepted<'_>,
    run: &str,
    answer: &Accept,
) -> Option<&'a str> {
    if answer.leg == "joined" {
        return Some("joined-review");
    }
    gate.single_seat
        .admitting(&answer.leg, run, &answer.head)
        .or_else(|| {
            (REQUIRED_LEGS
                .iter()
                .any(|(legs, _)| legs.contains(&answer.leg.as_str()))
                && REQUIRED_LEGS.iter().all(|(legs, _)| {
                    accepted.values().any(|(_, review)| {
                        review.head == answer.head && legs.contains(&review.leg.as_str())
                    })
                }))
            .then_some("required-seat-pair")
        })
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
            let counted = accepted.iter().any(|(run, (_, answer))| {
                answer.head == head && counting_rule(gate, &accepted, run, answer).is_some()
            });
            (observed && !counted).then_some(head)
        })
        .collect())
}

#[derive(Debug)]
pub(super) struct Admission {
    pub line: String,
    pub rule: String,
}

/// Return the answer and policy rule for the counted run of an exact part.
fn counted<'a>(
    gate: &'a AcceptGate,
    accepted: &Accepted<'a>,
    part: &PartIn,
) -> Option<(&'a PathBuf, &'a str)> {
    let (path, answer) = accepted.get(part.receipt.run_id.as_str())?;
    let rule = counting_rule(gate, accepted, &part.receipt.run_id, answer)?;
    (answer.head == part.head).then_some((*path, rule))
}

/// List each counted ACCEPT and the entry that admitted it, or name the unverified part and run.
pub(super) fn require(gate: &AcceptGate, parts: &[PartIn]) -> Result<Vec<Admission>, String> {
    let owners = part_answers(gate, parts)?;
    let accepted = unique(&owners);
    let mut lines = Vec::new();
    for part in parts {
        if gate.checks_only(part) {
            lines.push(Admission {
                line: format!(
                    "accept #{} head {} from writer {} checks",
                    part.pr, part.head, part.receipt.run_id
                ),
                rule: "writer-checks-only".into(),
            });
            continue;
        }
        if let Some((path, rule)) = counted(gate, &accepted, part) {
            let file = path.file_name().unwrap_or_default().to_string_lossy();
            lines.push(Admission {
                line: format!(
                    "accept #{} head {} run {} file {}",
                    part.pr,
                    part.head,
                    part.receipt.run_id,
                    file.escape_default()
                ),
                rule: rule.into(),
            });
            continue;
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

/// Open the answer directory only when some part needs a review answer.
fn part_answers(gate: &AcceptGate, parts: &[PartIn]) -> Result<Owners, String> {
    if !parts.is_empty() && parts.iter().all(|part| gate.checks_only(part)) {
        Ok(Owners::new())
    } else {
        all_answers(&gate.dir)
    }
}

/// Retain only parts tied to a counted answer at the original writer head.
pub(super) fn counted_parts(
    gate: &AcceptGate,
    parts: &[PartIn],
) -> Result<std::collections::BTreeSet<u64>, String> {
    let owners = part_answers(gate, parts)?;
    let accepted = unique(&owners);
    Ok(parts
        .iter()
        .filter(|part| gate.checks_only(part) || counted(gate, &accepted, part).is_some())
        .map(|part| part.pr)
        .collect())
}
