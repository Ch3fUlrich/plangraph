//! Live adapters for the GO evidence collector.
use super::go_collect::{collect, Local, Target};
use super::go_verify::{
    Approval, DeltaAcceptance, Evidence, KeeperSchema, Observed, Replay, WORKFLOW_PATH,
};
use super::{chain, git, go_statement, main_gh};
use crate::ci_watch::github::{self, Gh, Github};
use crate::keeper_commit_map::Aliases;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path, process::Command};

/// Read project-scoped GO decisions with their literal heads, including historical matches.
pub(super) fn approvals(
    text: &str,
    observed: &Observed,
    aliases: &Aliases,
) -> Result<Vec<Approval>, String> {
    let project = observed.repo.rsplit('/').next().unwrap_or(&observed.repo);
    let mut result = BTreeMap::new();
    for row in text.lines() {
        let columns = row.split('|').map(str::trim).collect::<Vec<_>>();
        let ["", id, scope, decision, ..] = columns.as_slice() else {
            continue;
        };
        if !crate::router_batch::decision_id(id) || (*scope != project && *scope != observed.repo) {
            continue;
        }
        let Some(statement) = go_statement::statement(decision) else {
            continue;
        };
        let Some((pr, head)) = go_statement::binding(statement, &observed.repo) else {
            continue;
        };
        if pr != observed.pr || !aliases.same(&head, &observed.pr_head) {
            continue;
        }
        let computed = super::go_publish::computed(statement, &observed.repo)?;
        if computed.is_some() && head != observed.pr_head {
            continue;
        }
        let approval = Approval {
            d_id: (*id).into(),
            repo: observed.repo.clone(),
            pr: observed.pr,
            head,
            migration: go_statement::migration_field(statement)?,
            computed,
        };
        if result
            .insert(*id, approval.clone())
            .is_some_and(|previous| previous != approval)
        {
            return Err(format!("conflicting GO decision {id}"));
        }
    }
    Ok(result.into_values().collect())
}

/// Read the decisions log from the data repository's forge main, rechecking the ref before use.
fn decision_ledger(data: &Path, observed: &Observed) -> Result<Vec<Approval>, String> {
    let repo = origin(data)?;
    let mut data_gh = Gh { repo };
    let read_tip = |gh: &mut Gh| {
        let row = gh.value("git/ref/heads/main")?;
        row["object"]["sha"]
            .as_str()
            .filter(|sha| chain::full_sha(sha))
            .map(str::to_owned)
            .ok_or_else(|| "decision ledger main has no full SHA".to_owned())
    };
    decision_ledger_at(data, observed, || read_tip(&mut data_gh))
}

/// Read an exact decision source and refuse a ref change during collection.
fn decision_ledger_at(
    data: &Path,
    observed: &Observed,
    mut read_tip: impl FnMut() -> Result<String, String>,
) -> Result<Vec<Approval>, String> {
    let tip = read_tip()?;
    if git::out(data, &["cat-file", "-e", &format!("{tip}^{{commit}}")]).is_err() {
        pg_worker_core::host_command::output(
            Command::new("git").current_dir(data).args([
                "fetch",
                "--quiet",
                "--no-tags",
                "--no-write-fetch-head",
                "--no-auto-maintenance",
                "--",
                "origin",
                &tip,
            ]),
            std::time::Duration::from_secs(60),
        )
        .map_err(|error| format!("fetch decision ledger commit {tip}: {error}"))?;
    }
    let text = git::out(
        data,
        &[
            "show",
            &format!("{tip}:{}", super::finish_row::DECISIONS_LOG),
        ],
    )?;
    if read_tip()? != tip {
        return Err("decision ledger ref drift while collecting GO evidence".into());
    }
    let project = observed.repo.rsplit('/').next().unwrap_or(&observed.repo);
    approvals(&text, observed, &Aliases::configured(project)?)
}

/// Resolve the forge repository name from a local checkout.
fn origin(repo: &Path) -> Result<String, String> {
    github::repository(&git::out(repo, &["remote", "get-url", "origin"])?)
}

/// Publish evidence assembled from verified replay and an optional verified delta seat.
pub(super) fn run(
    home: &Path,
    repo: &Path,
    flags: &BTreeMap<String, String>,
    replay: Replay,
    review_run: Option<String>,
    python: &dyn Fn() -> Command,
) -> Result<String, String> {
    let output = flags.get("evidence-out").ok_or("missing --evidence-out")?;
    let evidence = collect_live(home, repo, flags, replay, review_run, python)?;
    let bytes = serde_json::to_vec_pretty(&evidence).map_err(|e| e.to_string())?;
    pg_worker_core::run::record_io::atomic_write_private(Path::new(output), &bytes)
        .map_err(|e| e.to_string())?;
    Ok(format!(
        "GO-EVIDENCE #{} head {} run {} attempt {} jobs {}",
        evidence.pr,
        evidence.head,
        evidence.ci.run_id,
        evidence.ci.attempt,
        evidence.ci.jobs.len()
    ))
}

/// Return evidence directly to the publisher so a file cannot substitute for live reads.
pub(super) fn collect_live(
    home: &Path,
    repo: &Path,
    flags: &BTreeMap<String, String>,
    replay: Replay,
    review_run: Option<String>,
    python: &dyn Fn() -> Command,
) -> Result<Evidence, String> {
    let need = |key| flags.get(key).ok_or_else(|| format!("missing --{key}"));
    let id = |key| {
        need(key)?
            .parse::<u64>()
            .ok()
            .filter(|n| *n > 0)
            .ok_or_else(|| format!("invalid --{key}"))
    };
    let (slug, ledger) = main_gh::repo_and_ledger(home, Some(&origin(repo)?), "main")?;
    let data = Path::new(need("data-repo")?);
    let target = Target {
        repo: &slug,
        pr: id("pr")?,
        run: id("ci-run")?,
        attempt: u32::try_from(id("attempt")?).map_err(|_| "invalid --attempt")?,
        publisher: main_gh::ci_publisher(),
    };
    let mut forge = Gh { repo: slug.clone() };
    collect(&mut forge, target, |observed| {
        let head = &replay.train_sha;
        if head != &observed.pr_head {
            return Err("PR head differs from the replayed train".into());
        }
        let base = replay.main_in.as_deref().unwrap_or(&replay.base);
        let main = main_gh::answer_for(
            slug.clone(),
            "main",
            ledger,
            &main_gh::matrix_from_toml(main_gh::MATRIX)?,
        );
        let tree = git::out(repo, &["rev-parse", &format!("{head}^{{tree}}")])?;
        let workflow = git::bytes(repo, &["show", &format!("{head}:{WORKFLOW_PATH}")])?;
        let paths = git::bytes(
            repo,
            &[
                "diff",
                "--name-only",
                "--no-renames",
                "-z",
                base,
                head,
                "--",
            ],
        )?;
        let changed_paths = String::from_utf8(paths)
            .map_err(|_| "train has a non-UTF-8 path")?
            .split_terminator('\0')
            .map(str::to_owned)
            .collect();
        let keeper_schema = KeeperSchema {
            base: super::keeper_schema::at(repo, base, python)?,
            head: super::keeper_schema::at(repo, head, python)?,
        };
        let delta = review_run.map(|run_id| DeltaAcceptance {
            run_id,
            head: head.clone(),
            manifest: replay.manifest.clone(),
            accepted: true,
        });
        Ok(Local {
            tree,
            workflow_sha256: format!("{:x}", Sha256::digest(workflow)),
            approvals: decision_ledger(data, observed)?,
            delta,
            changed_paths,
            main,
            keeper_schema,
            replay,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::land::{build_tests::g, finish_row::DECISIONS_LOG};

    /// Collection can read an approved decision committed after the local data checkout was cloned.
    #[test]
    fn review_followup_decision_collection_fetches_missing_main_object() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("origin");
        let data = root.path().join("data");
        std::fs::create_dir(&source).unwrap();
        g(&source, &["init", "-qb", "main"]);
        g(&source, &["commit", "--allow-empty", "-qm", "base"]);
        g(root.path(), &["clone", "--no-local", "origin", "data"]);
        let head = "a".repeat(40);
        let path = source.join(DECISIONS_LOG);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, format!("| D-100 | repo | GO #9 GO-HEAD {head} |\n")).unwrap();
        g(&source, &["add", DECISIONS_LOG]);
        g(&source, &["commit", "-qm", "record approval"]);
        let tip = g(&source, &["rev-parse", "HEAD"]);
        assert!(git::out(&data, &["cat-file", "-t", &tip]).is_err());
        let observed = Observed {
            repo: "example/repo".into(),
            pr: 9,
            pr_head: head,
            pr_base: "main".into(),
            main_tip: "b".repeat(40),
        };
        let approvals = decision_ledger_at(&data, &observed, || Ok(tip.clone())).unwrap();
        assert_eq!(approvals.len(), 1);
        assert_eq!(approvals[0].d_id, "D-100");
    }
}
