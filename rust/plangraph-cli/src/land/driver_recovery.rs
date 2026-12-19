//! Rebuild red trains while retaining a handoff for each evicted part.
use super::{cli, combine, rebuild, remerge, Answer, Manifest, Pace, ParkedPart, Ready, Request};
use crate::ci_watch::logs;
use crate::land::split;
use serde_json::{json, Value};
use std::{collections::BTreeMap, path::Path};

/// Rebuild split candidates using the same receipt checks and complete publication as a train tick.
pub(super) fn drop_parts(
    repo: &Path,
    request: &Request,
    main: &Answer,
    ready: &Ready<'_>,
    hints: &[u64],
    log: &str,
    mut pace: Option<&mut Pace>,
) -> Result<Value, String> {
    let log = logs::scrub(log);
    let tests = logs::named_failures(&log);
    let parts = combine::source_parts(std::slice::from_ref(&ready.manifest))?;
    let (mut session, initial) = split::Session::new(parts);
    let mut evicted = Vec::new();
    let mut candidates = Vec::new();
    for action in session.red(&initial.id, hints, &log) {
        match action {
            split::Action::Evict { pr, head, .. } => {
                let part = ready
                    .manifest
                    .parts
                    .iter()
                    .find(|part| part.pr == pr && part.head == head)
                    .ok_or("drive: evicted part is absent from its verified manifest")?;
                let parked = ParkedPart {
                    pr,
                    writer_run: request
                        .batches
                        .accepted
                        .get(&head)
                        .and_then(|batch| batch.writer.clone()),
                    head,
                    train: ready.manifest.train_sha.clone(),
                    part_receipt: part.receipt.clone(),
                    tests: tests.clone(),
                    log: log.clone(),
                    items: crate::land::tick_recovery::part_items(
                        repo,
                        &ready.manifest.base,
                        part,
                    )?,
                };
                evicted.push(match &mut pace {
                    Some(pace) => json!(pace.park_part(parked)),
                    None => json!(parked),
                });
            }
            split::Action::Freeze(candidate) => {
                candidates.push(rebuild(repo, request, main, candidate.parts, &[])?);
            }
            _ => (),
        }
    }
    Ok(
        json!({"action":"recover_red","branch":ready.train.branch,"source_head":ready.manifest.train_sha,"evicted":evicted,
        "log":log,"candidates":candidates,"deferred":session.deferred()}),
    )
}
/// Refresh an existing candidate against main while keeping its original part reviews.
pub(super) fn refresh(
    repo: &Path,
    request: &Request,
    main: &Answer,
    ready: &Ready<'_>,
) -> Result<Value, String> {
    if ready
        .manifest
        .parts
        .iter()
        .any(|part| part.own_base.is_some())
    {
        let parts = combine::source_parts(std::slice::from_ref(&ready.manifest))?;
        let candidate = rebuild(repo, request, main, parts, &[])?;
        Ok(json!({"action":"test_parallel","candidates":[candidate]}))
    } else {
        remerge_one(repo, request, main, ready)
    }
}

/// Run the existing remerge command with the source's proof inputs and emit one new candidate.
fn remerge_one(
    repo: &Path,
    request: &Request,
    main: &Answer,
    ready: &Ready<'_>,
) -> Result<Value, String> {
    let train = ready.train;
    let name = &ready.manifest.build;
    crate::land::push::manifest_path(repo, &format!("land/train-{name}"))?;
    if name.contains('/') || name.contains('\\') {
        return Err("drive: invalid build name".into());
    }
    std::fs::create_dir_all(&request.out).map_err(|e| e.to_string())?;
    let out = request
        .out
        .join(format!("{name}-{}.manifest.json", main.tip));
    let mut flags = BTreeMap::from([
        ("repo".into(), repo.to_string_lossy().into_owned()),
        ("branch".into(), train.branch.clone()),
        ("main".into(), main.tip.clone()),
        ("manifest".into(), train.manifest.clone()),
        ("parts".into(), train.parts.clone()),
        ("open".into(), train.open.clone()),
        ("freeze".into(), train.freeze.clone()),
        ("result".into(), train.result.clone()),
        ("protected".into(), request.protected.join(",")),
        ("out".into(), out.to_string_lossy().into_owned()),
    ]);
    if let Some(log) = &train.resolution_log {
        flags.insert("resolution-log".into(), log.clone());
    }
    if request.protected.is_empty() {
        flags.remove("protected");
    }
    remerge::run(&flags)?;
    let next: Manifest = cli::read(&out.to_string_lossy())?;
    Ok(json!({"action":"test_remerge","branch":train.branch,"head":next.train_sha,"manifest":out}))
}
