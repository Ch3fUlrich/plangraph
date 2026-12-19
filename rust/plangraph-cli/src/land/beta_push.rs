//! Beta may carry open part heads only after the land driver freezes and verifies the candidate.
use super::{accept, chain, delivery, git, go_collect, main_gh, train};
use crate::ci_watch::github::{self, Gh, Github};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
struct Admission {
    head: String,
    main: String,
    branch: String,
    pull: u64,
    parts: Vec<(u64, String)>,
}

/// Only the two exact train destinations consume this proof.
fn is_beta(reference: &str) -> bool {
    matches!(reference, "refs/heads/beta" | "refs/heads/beta-2")
}

/// Require frozen admission for beta and use the open-PR check for other destinations.
pub fn gate(args: &[String]) -> i32 {
    let repo = Path::new(".");
    gate_with(
        args,
        |head, main| check(repo, head, main),
        |branch, head| super::check_ci_push(repo, branch, head),
        |head| super::new_ci_jobs::check_beta(repo, head),
    )
}

/// Interpret the hook arguments and run the candidate gates.
fn gate_with(
    args: &[String],
    check: impl FnOnce(&str, &str) -> Result<Option<String>, String>,
    prior_ci: impl Fn(&str, &str) -> Result<(), String>,
    beta_jobs: impl FnOnce(&str) -> Result<Vec<String>, String>,
) -> i32 {
    if !args.first().is_some_and(|reference| is_beta(reference)) {
        return pg_hook::pre_push::run_with_prior_ci(args, prior_ci);
    }
    let (base, head) = match args {
        [_, _, base, head] | [_, _, _, _, base, head]
            if chain::full_sha(base) && chain::full_sha(head) =>
        {
            (base, head)
        }
        _ => {
            eprintln!("pre-push: invalid beta admission arguments: push refused");
            return 2;
        }
    };
    match check(head, base).and_then(|admitted| {
        if let Some(branch) = admitted.as_deref() {
            prior_ci(branch, head)?;
            for proof in beta_jobs(head)? {
                println!("{proof}");
            }
        }
        Ok(admitted)
    }) {
        Ok(Some(_)) => {
            eprintln!("pre-push: beta candidate {head} admitted with frozen parts and green CI");
            0
        }
        Ok(None) => {
            eprintln!("pre-push: beta candidate {head} lacks frozen train admission: push refused");
            1
        }
        Err(reason) => {
            eprintln!("pre-push: {reason}: push refused");
            1
        }
    }
}

/// Locate the driver's candidate-bound admission in the repository's shared Git directory.
fn path(repo: &Path, head: &str) -> Result<PathBuf, String> {
    if !chain::full_sha(head) {
        return Err("beta candidate head is not a full SHA".into());
    }
    let common = git::out(
        repo,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    Ok(Path::new(&common)
        .join("plangraph/beta-reviewed-admissions")
        .join(format!("{head}.json")))
}

/// Freeze exact accepted part heads from the driver's already replayed, green candidate.
pub(super) fn record(
    repo: &Path,
    main: &str,
    branch: &str,
    manifest: &train::Manifest,
    gate: &accept::AcceptGate,
) -> Result<(), String> {
    use super::tick_forge::{Forge, LandingForge};
    let slug = repository(repo)?;
    let mut forge = Forge {
        gh: Gh { repo: slug.clone() },
        check_home: PathBuf::new(),
    };
    let parts = manifest
        .parts
        .iter()
        .map(train::PartIn::from)
        .collect::<Vec<_>>();
    accept::require(&gate.for_promotion(), &parts)?;
    let candidates = forge.open_trains()?;
    record_with(
        repo,
        main,
        branch,
        manifest,
        &slug,
        &mut forge.gh,
        &candidates,
    )
}

/// Verify the published candidate and persist its exact reviewed part binding once.
fn record_with(
    repo: &Path,
    main: &str,
    branch: &str,
    manifest: &train::Manifest,
    slug: &str,
    gh: &mut impl Github,
    candidates: &[super::tick_forge::Pull],
) -> Result<(), String> {
    let mut candidate = candidates
        .iter()
        .filter(|pull| pull.branch == branch && pull.head == manifest.train_sha);
    let pull = candidate
        .next()
        .ok_or("beta requires an open CI candidate PR")?;
    if candidate.next().is_some() {
        return Err("beta candidate PR is ambiguous".into());
    }
    let admission = Admission {
        head: manifest.train_sha.clone(),
        main: main.to_owned(),
        branch: branch.to_owned(),
        pull: pull.number,
        parts: manifest
            .parts
            .iter()
            .map(|part| (part.pr, part.head.clone()))
            .collect(),
    };
    verify(repo, &admission, &admission.head, main, slug, gh)?;
    delivery::record(repo, manifest)?;
    let path = path(repo, &admission.head)?;
    pg_worker_core::run::record_io::ensure_private_dir(
        path.parent().ok_or("beta admission directory missing")?,
    )
    .map_err(|error| error.to_string())?;
    let _lock = crate::atomic::lock(&path).map_err(|error| error.to_string())?;
    if let Some(previous) = read(&path)? {
        return if previous == admission {
            Ok(())
        } else {
            Err("beta admission differs from the frozen candidate".into())
        };
    }
    let bytes = serde_json::to_vec(&admission).map_err(|error| error.to_string())?;
    pg_worker_core::run::record_io::atomic_write_private(&path, &bytes)
        .map_err(|error| error.to_string())
}

/// Read the immutable candidate receipt, if the land driver has produced one.
fn read(path: &Path) -> Result<Option<Admission>, String> {
    crate::atomic::regular(path).map_err(|error| error.to_string())?;
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|err| err.to_string()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.to_string()),
    }
}

/// Resolve the same forge repository for both driver and hook.
fn repository(repo: &Path) -> Result<String, String> {
    github::repository(&git::out(repo, &["remote", "get-url", "origin"])?)
}

/// Recheck the exact candidate and current forge facts at push time.
fn check(repo: &Path, head: &str, main: &str) -> Result<Option<String>, String> {
    let Some(admission) = read(&path(repo, head)?)? else {
        return Ok(None);
    };
    let frozen = delivery::heads(repo)?;
    if frozen.get(head).is_none_or(|heads| {
        !heads
            .iter()
            .map(String::as_str)
            .eq(admission.parts.iter().map(|(_, sha)| sha.as_str()))
    }) {
        return Err("beta admission differs from the frozen train parts".into());
    }
    let slug = repository(repo)?;
    verify(
        repo,
        &admission,
        head,
        main,
        &slug,
        &mut Gh { repo: slug.clone() },
    )?;
    Ok(Some(admission.branch))
}

/// Reject extra history through the exact candidate binding and refuse stale part and CI evidence.
fn verify(
    repo: &Path,
    candidate: &Admission,
    head: &str,
    main: &str,
    slug: &str,
    gh: &mut impl Github,
) -> Result<(), String> {
    if candidate.head != head
        || candidate.main != main
        || candidate.parts.is_empty()
        || !super::push::is_train_branch(&candidate.branch)
        || !git::is_ancestor(repo, main, head)?
        || main == head
    {
        return Err("beta head or main differs from the replayed candidate".into());
    }
    let archives = delivery::heads(repo)?;
    for (train, parts) in archives {
        if candidate.parts.iter().any(|(_, sha)| parts.contains(sha))
            && git::is_ancestor(repo, &train, main)?
        {
            return Err("beta candidate includes an already-landed part".into());
        }
    }
    for (number, sha) in &candidate.parts {
        if git::is_ancestor(repo, sha, main)? {
            return Err(format!("beta part #{number} is already landed"));
        }
        let row = gh.value(&format!("pulls/{number}"))?;
        if row["number"].as_u64() != Some(*number)
            || row["state"] != "open"
            || row["head"]["sha"] != *sha
        {
            return Err(format!("beta part #{number} has moved or closed"));
        }
    }
    let publisher = main_gh::ci_publisher();
    let runs = gh.pages(
        &format!(
            "actions/workflows/tests.yml/runs?event=workflow_dispatch&head_sha={head}&per_page=100"
        ),
        Some("workflow_runs"),
    )?;
    for row in runs {
        if row["head_sha"] != head || row["head_branch"] != candidate.branch {
            continue;
        }
        let run = row["id"]
            .as_u64()
            .filter(|id| *id > 0)
            .ok_or("invalid dispatch run ID")?;
        let attempt = go_collect::attempt_number(&row)?;
        let target = go_collect::Target {
            repo: slug,
            pr: candidate.pull,
            run,
            attempt,
            publisher,
        };
        let latest = gh.value(&format!("actions/runs/{run}"))?;
        if latest["event"] == super::go_verify::DISPATCH_EVENT
            && go_collect::green_candidate(gh, target, &latest, head, main, &candidate.branch)?
        {
            return Ok(());
        }
    }
    let tree = git::out(repo, &["rev-parse", &format!("{head}^{{tree}}")])?;
    let statuses = gh.pages(&format!("commits/{head}/statuses?per_page=100"), None)?;
    for (run, attempts) in super::ci_full::attempts(&statuses, &tree, publisher)
        .into_iter()
        .rev()
    {
        let Some((attempt, (_, true))) = attempts.last_key_value() else {
            continue;
        };
        let target = go_collect::Target {
            repo: slug,
            pr: candidate.pull,
            run,
            attempt: *attempt,
            publisher,
        };
        let latest = gh.value(&format!("actions/runs/{run}"))?;
        if !go_collect::green_candidate(gh, target, &latest, head, main, &candidate.branch)? {
            continue;
        }
        return Ok(());
    }
    Err("beta requires current green full CI of the exact candidate tree".into())
}

#[cfg(test)]
#[path = "beta_push_tests.rs"]
mod tests;
