//! Scheduled cleanup of terminal native run worktrees, while retaining their run records.
use crate::{
    cleanup_policy::{self, Policy},
    disk_hygiene::{git, scan_until, Guards, HygieneInventory, Report},
    merged_sweep, reap_journal, reap_run_dirs, sweep_runs, worktree,
};
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

const IDLE: Duration = Duration::from_secs(3 * 86_400);

/// Find terminal native runs across repositories, rechecking ownership under the writer and
/// worktree locks before removing any checkout. Keeps logs and refs for the approved reaper.
pub fn sweep_finished_runs(
    state: &Path,
    pins: &Path,
    now: SystemTime,
    end: Instant,
    apply: bool,
    inventory: impl Fn(Instant) -> io::Result<HygieneInventory>,
) -> io::Result<Report> {
    let mut report = Report {
        dry_run: !apply,
        ..Report::default()
    };
    let root = state.join("runs");
    let entries = match fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(report),
        Err(error) => return Err(error),
    };
    reap_journal::directory(&root)?;
    let guards = Guards::load(pins, state)?;
    for entry in entries {
        if Instant::now() >= end {
            report
                .skipped
                .push("finished run worktrees: discovery budget exhausted".into());
            break;
        }
        let run = entry?.path();
        let worktree = run.join("worktree");
        if !worktree
            .join(".git")
            .symlink_metadata()
            .is_ok_and(|meta| meta.is_file())
        {
            continue;
        }
        let result = (|| -> io::Result<Option<u64>> {
            reap_journal::directory(&run)?;
            let meta = reap_journal::directory(&worktree)?;
            if now.duration_since(meta.modified()?).unwrap_or_default() <= IDLE {
                return Ok(None);
            }
            let Some(repo) = owner(&run, &worktree)? else {
                return Ok(None);
            };
            Policy::load()?.check(&worktree, Some(&repo))?;
            if guards.protects(&worktree) {
                return Err(io::Error::other("pinned or in use"));
            }
            let _creation;
            let _writer;
            if apply {
                _creation = worktree::mutation_lock(&repo).map_err(io::Error::other)?;
                _writer = reap_run_dirs::lock_writer(&run)?;
                if owner(&run, &worktree)?.as_deref() != Some(&repo)
                    || Guards::load(pins, state)?.protects(&worktree)
                    || !reap_journal::directory(&worktree).is_ok_and(|fresh| {
                        crate::disk_hygiene::file_identity(&fresh)
                            == crate::disk_hygiene::file_identity(&meta)
                    })
                {
                    return Err(io::Error::other("run worktree changed"));
                }
            }
            let registration = merged_sweep::inventory(&repo)?
                .into_iter()
                .find(|tree| {
                    !tree.is_main && tree.protection.is_none() && Path::new(&tree.path) == worktree
                })
                .ok_or_else(|| io::Error::other("linked worktree unavailable or locked"))?;
            reap_journal::check_mounts(&worktree)?;
            merged_sweep::verify_checkout(&registration)?;
            git(
                &repo,
                &[
                    "merge-base",
                    "--is-ancestor",
                    &registration.head,
                    "refs/remotes/origin/main",
                ],
            )
            .map_err(|_| io::Error::other("run worktree HEAD is not contained in origin/main"))?;
            let (bytes, newest) = scan_until(&worktree, &mut |_| Instant::now() < end)?;
            if now.duration_since(newest).unwrap_or_default() <= IDLE {
                return Ok(None);
            }
            if inventory(end)?.blocks(&worktree) || Instant::now() >= end {
                return Err(io::Error::other(
                    "process inventory or cleanup budget protects run",
                ));
            }
            if apply {
                cleanup_policy::remove(
                    &worktree,
                    Some(&repo),
                    Some(state),
                    "finished-run-worktree",
                    || {
                        crate::git::git(&repo, &["worktree", "remove", "--", &registration.path])
                            .map(drop)
                            .map_err(io::Error::other)
                    },
                )?;
            }
            Ok(Some(bytes))
        })();
        match result {
            Ok(Some(bytes)) => {
                report.actions.push(format!(
                    "{} {} bytes={bytes}",
                    if apply { "removed" } else { "would-remove" },
                    worktree.display()
                ));
                if apply {
                    report.freed_bytes = report.freed_bytes.saturating_add(bytes);
                }
            }
            Ok(None) => {}
            Err(error) => report
                .skipped
                .push(format!("{}: {error}", worktree.display())),
        }
    }
    Ok(report)
}

/// Read the terminal run and its recorded checkout and repository identity.
fn owner(run: &Path, checkout: &Path) -> io::Result<Option<PathBuf>> {
    let path = run.join("record.json");
    if !path.symlink_metadata()?.is_file() {
        return Err(io::Error::other("run record is not a regular file"));
    }
    let row: serde_json::Value = serde_json::from_slice(&fs::read(path)?)?;
    if !sweep_runs::finished(&row)? || crate::run::review_signal::is_origin_copy(&row) {
        return Ok(None);
    }
    if !sweep_runs::paths(&row)?.iter().any(|path| path == checkout) {
        return Err(io::Error::other("run checkout ownership unavailable"));
    }
    let repo = row["repo"]
        .as_str()
        .map(Path::new)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| io::Error::other("run repository ownership unavailable"))?;
    Policy::load()?.check(checkout, Some(repo))?;
    Ok(Some(repo.canonicalize()?))
}
