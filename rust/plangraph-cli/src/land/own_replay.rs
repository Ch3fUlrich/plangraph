//! Prepare the train merge's second parent from an accepted batch's own commits.
use super::train::PartIn;
use super::{cut, git};
use pg_worker_core::run::record::valid_run_id;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// A linear batch range must begin at its pinned writer base.
pub(super) fn source_commits(repo: &Path, base: &str, head: &str) -> Result<Vec<String>, String> {
    if !super::chain::full_sha(base)
        || !super::chain::full_sha(head)
        || !git::is_ancestor(repo, base, head)?
    {
        return Err(format!("invalid writer range {base}..{head}"));
    }
    let range = format!("{base}..{head}");
    if !git::out(repo, &["rev-list", "--merges", &range])?.is_empty() {
        return Err(format!("writer range {range} contains a merge"));
    }
    let commits = git::commits(repo, &range)?;
    if commits.is_empty() {
        return Err(format!("writer range {range} has no commits"));
    }
    Ok(commits)
}

/// The admitted range and owner of an exact accepted native writer head.
pub(super) struct NativeBatch {
    pub(super) base: String,
    pub(super) writer: Option<String>,
    pub(super) seats: BTreeSet<String>,
    pub(super) checked_at: Option<i64>,
}

impl NativeBatch {
    /// Pin the READY part to its writer, base and counted receipt.
    fn bind(&self, part: &mut PartIn) -> bool {
        let Some(writer) = self.writer.as_deref() else {
            return false;
        };
        if part.check_receipt().is_err()
            || (self.checked_at.is_none() && !self.seats.contains(&part.receipt.run_id))
            || part
                .own_base
                .as_ref()
                .is_some_and(|base| base != &self.base)
            || part
                .receipt
                .writer_run_id
                .as_deref()
                .is_some_and(|id| id != writer)
        {
            return false;
        }
        part.own_base = Some(self.base.clone());
        part.receipt.writer_run_id = Some(writer.to_owned());
        if !self.seats.contains(&part.receipt.run_id) {
            part.receipt.run_id = writer.to_owned();
        }
        true
    }
}

/// Native heads observed on the writer host and the subset that earned an exact-head receipt.
#[derive(Default)]
pub(super) struct NativeBatches {
    observed: BTreeSet<String>,
    pub(super) accepted: BTreeMap<String, NativeBatch>,
}

impl NativeBatches {
    /// Prefer bound native parts, falling back to legacy parts only when no native head binds.
    pub(super) fn admitted<T>(
        &self,
        ready: Vec<T>,
        native_only: bool,
        part: impl Fn(&mut T) -> &mut PartIn,
    ) -> (bool, Vec<T>) {
        let mut native = Vec::new();
        let mut legacy = Vec::new();
        let mut had_native = false;
        for mut row in ready {
            let candidate = part(&mut row);
            if self.is_native(std::iter::once(&*candidate)) {
                had_native = true;
                if self.bind_part(candidate) {
                    native.push(row);
                }
            } else {
                legacy.push(row);
            }
        }
        if native_only || !native.is_empty() || had_native && legacy.is_empty() {
            (true, native)
        } else {
            (false, legacy)
        }
    }

    /// Recognize native selections before checking receipts, including heads still awaiting approval.
    pub(super) fn is_native<'a>(&self, mut parts: impl Iterator<Item = &'a PartIn>) -> bool {
        parts.any(|part| {
            part.own_base.is_some()
                || part.receipt.writer_run_id.is_some()
                || self.observed.contains(&part.head)
        })
    }

    /// Attach the valid writer receipt to a READY part or explain why admission skipped it.
    pub(super) fn bind_part(&self, part: &mut PartIn) -> bool {
        if self
            .accepted
            .get(&part.head)
            .is_some_and(|batch| batch.bind(part))
        {
            return true;
        }
        eprintln!(
            "admission: part #{} has no matching green writer receipt for {}",
            part.pr, part.head
        );
        false
    }
}

/// Discover native heads and accepted replay ranges in shared and host-scoped state.
pub(super) fn native_batches(home: &Path, repo: &Path) -> Result<NativeBatches, String> {
    let state = home.join(".local/state/plangraph");
    let repo = repo.canonicalize().map_err(|error| error.to_string())?;
    let mut batches = NativeBatches::default();
    read_native_batches(&state.join("runs"), &repo, &mut batches)?;
    for host in entries_if_present(&state.join("hosts"))? {
        let host = host.map_err(|error| error.to_string())?;
        if host
            .file_type()
            .map_err(|error| error.to_string())?
            .is_dir()
        {
            read_native_batches(&host.path().join("runs"), &repo, &mut batches)?;
        }
    }
    Ok(batches)
}

/// An unused state directory is empty. Other access failures reach the caller.
fn entries_if_present(
    path: &Path,
) -> Result<impl Iterator<Item = std::io::Result<std::fs::DirEntry>>, String> {
    let entries = match std::fs::read_dir(path) {
        Ok(entries) => Some(entries),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.to_string()),
    };
    Ok(entries.into_iter().flatten())
}

/// Collect observed heads and validate admission, review and check pins for replay.
fn read_native_batches(
    root: &Path,
    repo: &Path,
    batches: &mut NativeBatches,
) -> Result<(), String> {
    for row in entries_if_present(root)? {
        let row = row.map_err(|error| error.to_string())?;
        let path = row.path().join("record.json");
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.to_string()),
        };
        let record: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
        if record["run_kind"] != "native-codex" {
            continue;
        }
        let scope = record["repo"]
            .as_str()
            .and_then(|path| Path::new(path).canonicalize().ok());
        if scope.as_deref() != Some(repo) {
            continue;
        }
        let directory = row.file_name();
        let Some(writer) = record["run_id"]
            .as_str()
            .filter(|run| valid_run_id(run) && directory.to_str() == Some(run))
        else {
            continue;
        };
        let base = record["admitted_base_sha"].as_str();
        let reviews = record["reviews"].as_array().map_or(&[][..], Vec::as_slice);
        let heads = record["final_head"]
            .as_str()
            .into_iter()
            .chain(reviews.iter().filter_map(|review| review["head"].as_str()));
        batches.observed.extend(
            heads
                .filter(|head| Some(*head) != base && super::chain::full_sha(head))
                .map(str::to_owned),
        );
        let Some(base) = base.filter(|sha| super::chain::full_sha(sha)) else {
            continue;
        };
        if let Some((head, at)) = writer_checked_head(&record, base) {
            merge_batch(
                &mut batches.accepted,
                head,
                base,
                writer,
                BTreeSet::new(),
                Some(at),
            )?;
        }
        for review in reviews {
            let acceptance = &review["head_acceptance"];
            let Some(head) = acceptance["head"]
                .as_str()
                .filter(|sha| super::chain::full_sha(sha))
            else {
                continue;
            };
            if review["verdict"] != "ACCEPT"
                || review["head"] != head
                || !checked_head(&record, head)
            {
                continue;
            }
            let Some(seats) = acceptance["seat_runs"]
                .as_array()
                .and_then(|seats| {
                    seats
                        .iter()
                        .map(|seat| {
                            seat.as_str()
                                .filter(|id| valid_run_id(id))
                                .map(str::to_owned)
                        })
                        .collect::<Option<BTreeSet<_>>>()
                })
                .filter(|seats| !seats.is_empty())
            else {
                continue;
            };
            merge_batch(&mut batches.accepted, head, base, writer, seats, None)?;
        }
    }
    Ok(())
}

/// Read a check-only receipt bound to the current writer head and an empty review route.
fn writer_checked_head<'a>(record: &'a serde_json::Value, base: &str) -> Option<(&'a str, i64)> {
    let checked = &record["writer_checks_only"];
    let head = checked["head"].as_str()?;
    let at = checked["accepted_at"].as_f64()?;
    (head != base
        && super::chain::full_sha(head)
        && at.is_finite()
        && at >= 1.0
        && record["final_head"] == head
        && record["review_status"] == "deferred_to_batch_seat"
        && record["review_causes"]
            .as_array()
            .is_some_and(|causes| !causes.is_empty())
        && checked_head(record, head))
    .then_some((head, at as i64))
}

/// Require the writer's stamp for the exact admitted head.
fn checked_head(record: &serde_json::Value, head: &str) -> bool {
    record["fast_checks"]["head"] == head && record["fast_checks"]["status"] == "passed"
}

/// Combine receipts from the same writer and refuse heads with ambiguous ownership.
fn merge_batch(
    batches: &mut BTreeMap<String, NativeBatch>,
    head: &str,
    base: &str,
    writer: &str,
    seats: BTreeSet<String>,
    checked_at: Option<i64>,
) -> Result<(), String> {
    if let Some(previous) = batches.get_mut(head) {
        if previous.base != base {
            return Err(format!(
                "conflicting writer ranges for accepted head {head}"
            ));
        }
        if previous.writer.as_deref() == Some(writer) {
            previous.seats.extend(seats);
            previous.checked_at = previous.checked_at.max(checked_at);
        } else {
            previous.writer = None;
        }
    } else {
        batches.insert(
            head.into(),
            NativeBatch {
                base: base.into(),
                writer: Some(writer.to_owned()),
                seats,
                checked_at,
            },
        );
    }
    Ok(())
}

/// Replay onto the current prefix, then restore the scratch checkout to that prefix.
/// Returning no merge parent means that the accepted batch cannot yet apply.
pub(super) fn prepare(
    checkout: &Path,
    prefix: &str,
    commits: &[String],
    date: &str,
) -> Result<Option<String>, String> {
    let replayed = commits
        .iter()
        .try_for_each(|commit| cut::pick_at(checkout, commit, Some(date)));
    let parent = match replayed {
        Ok(()) => Some(git::out(checkout, &["rev-parse", "HEAD"])?),
        Err(error) => {
            if git::out(checkout, &["rev-parse", "--verify", "CHERRY_PICK_HEAD"]).is_err() {
                return Err(error);
            }
            git::out(checkout, &["cherry-pick", "--abort"])?;
            None
        }
    };
    git::out(checkout, &["checkout", "-q", "--detach", prefix])?;
    Ok(parent)
}
