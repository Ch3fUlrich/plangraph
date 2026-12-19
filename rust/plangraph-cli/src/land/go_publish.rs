//! Compute and publish a GO for one frozen train through the protected decisions branch.
use super::accept::{self, AcceptGate};
use super::finish::{self, Finish, Host, RealHost};
use super::finish_row::{self as rows, DECISIONS_LOG};
use super::go_verify::{self, Computed, Evidence, Pins, Replay};
use super::tick_forge::{Forge, LandingForge};
use super::train::{Manifest, PartIn};
use super::{chain, finish_cli, git, go_collect_cli, go_statement};
use crate::ci_watch::github::{self, Gh, Github};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Collect actual READY, replay, CI and item evidence and publish through the existing data PR path.
pub(super) fn run(
    home: &Path,
    repo: &Path,
    manifest: &Manifest,
    flags: &BTreeMap<String, String>,
    replay: Replay,
    review_run: Option<String>,
    python: &dyn Fn() -> Command,
) -> Result<String, String> {
    let data = flags.get("data-repo").ok_or("missing --data-repo")?;
    decision_snapshot(Path::new(data))?;
    let collect = || {
        go_collect_cli::collect_live(
            home,
            repo,
            flags,
            replay.clone(),
            review_run.clone(),
            python,
        )
    };
    let evidence = collect()?;
    let repo_arg = repo.to_string_lossy();
    let pr_arg = evidence.pr.to_string();
    let base = evidence.replay.main_in.as_deref().unwrap_or(&evidence.base);
    let apply = match flags.get("apply").map(String::as_str) {
        None | Some("no") => false,
        Some("yes") => true,
        Some(_) => return Err("go-publish: --apply expects yes or no".into()),
    };
    let mut finish_args = [
        "--pr",
        &pr_arg,
        "--previous-main",
        base,
        "--data-repo",
        data,
        "--repo",
        &repo_arg,
        "--by",
        "Plangraph computed landing gate",
    ]
    .map(str::to_owned)
    .to_vec();
    if apply {
        finish_args.push("--apply".into());
    }
    let f = finish_cli::parse(&finish_args, &|key| std::env::var(key).ok())?;
    let data_slug = github::repository(&git::out(&f.data_repo, &["remote", "get-url", "origin"])?)?;
    let accept = AcceptGate::configured(
        PathBuf::from(flags.get("accept-dir").ok_or("missing --accept-dir")?),
        flags.get("single-seat").map(String::as_str),
    )?;
    let mut host = RealHost;
    let keys = finish::train_keys(&f, &mut host, &evidence.head, base)?;
    let project = evidence
        .repo
        .rsplit('/')
        .next()
        .ok_or("go-publish: invalid repository")?;
    let gate = |host: &mut dyn Host, observed: &Evidence| {
        let refusals = go_verify::verify_candidate(observed, &Pins::protected()?);
        if !refusals.is_empty() {
            return Err(refusals
                .into_iter()
                .map(|r| format!("{}: {}", r.code, r.detail))
                .collect::<Vec<_>>()
                .join("\n"));
        }
        let parts = manifest.parts.iter().map(PartIn::from).collect::<Vec<_>>();
        accept::require(&accept, &parts)?;
        let mut forge = Forge {
            gh: Gh {
                repo: observed.repo.clone(),
            },
            check_home: home.into(),
        };
        let pull = forge.gh.value(&format!("pulls/{}", observed.pr))?;
        if pull["state"] != "open" || pull["head"]["sha"] != observed.head {
            return Err("go-publish: train is no longer open at the verified head".into());
        }
        for part in parts {
            forge.require_part(part.pr, &part.head)?;
        }
        check_keys(&f, host, &keys, &observed.head, &cell(observed, &keys))?;
        Ok::<_, String>(())
    };
    gate(&mut host, &evidence)?;
    let cell = cell(&evidence, &keys);
    if !apply {
        return Ok(cell);
    }

    let common = git::out(
        &f.data_repo,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    let _lock = crate::atomic::try_lock(&Path::new(&common).join("computed-go"))
        .map_err(|error| format!("go-publish: {error}"))?;
    for _ in 0..3 {
        let (tip, text) = decision_snapshot(&f.data_repo)?;
        if let Some(decision) = readback(&text, project, &cell, &evidence)? {
            return Ok(format!(
                "GO-PUBLISHED D-{decision} #{} {}",
                evidence.pr, evidence.head
            ));
        }
        let decision = rows::next_decision(&[&text]);
        let table_row = rows::table_row(decision, project, &cell);
        let branch = row_branch(decision, evidence.pr, &tip, &table_row);
        let mut revalidate = |host: &mut dyn Host| {
            if decision_tip(&f.data_repo)? != tip {
                return Err("decisions main moved".into());
            }
            let fresh = collect()?;
            if fresh.observed != evidence.observed
                || fresh.ci != evidence.ci
                || fresh.replay != evidence.replay
            {
                return Err("GO evidence changed while publishing".into());
            }
            gate(host, &fresh)
        };
        let result = revalidate(&mut host)
            .and_then(|()| stale_rows::close(&f, &mut host, &data_slug, &branch, &tip, &evidence))
            .and_then(|()| {
                publish_row(
                    &f,
                    &mut host,
                    &data_slug,
                    &branch,
                    decision,
                    &tip,
                    &text,
                    &table_row,
                    &mut revalidate,
                )
            });
        let (_, latest) = decision_snapshot(&f.data_repo)?;
        if let Some(found) = readback(&latest, project, &cell, &evidence)? {
            return Ok(format!(
                "GO-PUBLISHED D-{found} #{} {}",
                evidence.pr, evidence.head
            ));
        }
        match result {
            Err(_) if decision_tip(&f.data_repo)? != tip => continue,
            Err(error) => return Err(error),
            Ok(_) => return Err("go-publish: merged row missing from decisions main".into()),
        }
    }
    Err("go-publish: decisions main moved during three publications".into())
}

/// Format the exact authorization identity with the canonical GO key block.
fn cell(e: &Evidence, keys: &[String]) -> String {
    let migration = if e.keeper_schema.head > e.keeper_schema.base {
        format!("; MIGRATION {};", e.keeper_schema.head)
    } else {
        String::new()
    };
    format!(
        "GO #{} GO-HEAD {} GO-REPOSITORY {} GO-BASE {} GO-TREE {} GO-MANIFEST {} CI-RUN {} CI-ATTEMPT {}{migration} GO-KEYS [{}]",
        e.pr, e.head, e.repo, e.replay.main_in.as_deref().unwrap_or(&e.base), e.tree, e.manifest,
        e.ci.run_id, e.ci.attempt, keys.join(",")
    )
}

/// Read every computed binding field once and require the scoped forge repository.
pub(super) fn computed(statement: &str, repo: &str) -> Result<Option<Computed>, String> {
    let proof = statement
        .split_once(" GO-KEYS [")
        .map_or(statement, |(proof, _)| proof);
    let words = proof
        .split(|c: char| c.is_whitespace() || c == ';')
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>();
    let field = |key: &str| {
        let mut values = words.windows(2).filter(|pair| pair[0] == key);
        let value = values.next()?[1];
        values.next().is_none().then_some(value)
    };
    if !words.contains(&"GO-REPOSITORY") {
        return Ok(None);
    }
    let parse = || {
        (field("GO-REPOSITORY")? == repo).then_some(Computed {
            base: field("GO-BASE").filter(|sha| chain::full_sha(sha))?.into(),
            tree: field("GO-TREE").filter(|sha| chain::full_sha(sha))?.into(),
            manifest: field("GO-MANIFEST")
                .filter(|digest| {
                    digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit())
                })?
                .into(),
            run: field("CI-RUN")?.parse().ok().filter(|id| *id > 0)?,
            attempt: field("CI-ATTEMPT")?.parse().ok().filter(|n| *n > 0)?,
        })
    };
    parse()
        .map(Some)
        .ok_or("malformed or unscoped computed GO binding".into())
}

/// Validate the delivered key block and require every key to be open on the keeper.
fn check_keys(
    f: &Finish,
    host: &mut dyn Host,
    keys: &[String],
    head: &str,
    cell: &str,
) -> Result<(), String> {
    if keys.is_empty() {
        return Err("go-publish: train has no delivered Plan-Item keys".into());
    }
    let keeper = |args: &[&str]| {
        let mut command = Command::new(&f.keeper_router[0]);
        command.args(&f.keeper_router[1..]).args(args);
        command
    };
    let checked = host.run(keeper(&[
        "go-row",
        "check",
        "--repo",
        &f.repo.to_string_lossy(),
        "--head",
        head,
        "--exclude",
        &f.previous_main,
        "--row",
        cell,
    ]))?;
    if checked.trim() != "accept" {
        return Err(format!(
            "go-publish: keeper refused the key block: {}",
            checked.trim()
        ));
    }
    for key in keys {
        if !host
            .run(keeper(&["show", key]))?
            .lines()
            .any(|line| line == "state open" || line.starts_with("state open |"))
        {
            return Err(format!("go-publish: item {key} is not open"));
        }
    }
    Ok(())
}

/// Read the live protected branch without treating a local tracking ref as authority.
fn decision_tip(repo: &Path) -> Result<String, String> {
    let refname = "refs/heads/main";
    let listing = git::out(repo, &["ls-remote", "--exit-code", "origin", refname])?;
    listing
        .split_once('\t')
        .filter(|(sha, name)| chain::full_sha(sha) && *name == refname)
        .map(|(sha, _)| sha.to_owned())
        .ok_or("go-publish: decisions main has no exact tip".into())
}

/// Fetch decisions main and return its content only while it names the fetched commit.
fn decision_snapshot(repo: &Path) -> Result<(String, String), String> {
    git::out(
        repo,
        &[
            "fetch",
            "--quiet",
            "origin",
            "refs/heads/main:refs/remotes/origin/main",
        ],
    )?;
    let tip = git::out(repo, &["rev-parse", "refs/remotes/origin/main"])?;
    if decision_tip(repo)? != tip {
        return Err("go-publish: decisions main moved during read".into());
    }
    let bytes = git::bytes(repo, &["show", &format!("{tip}:{DECISIONS_LOG}")])?;
    let text = String::from_utf8(bytes).map_err(|e| e.to_string())?;
    Ok((tip, text))
}

/// Require a single matching row and its canonical PR and head binding on the protected branch.
fn readback(text: &str, project: &str, cell: &str, e: &Evidence) -> Result<Option<u64>, String> {
    let mut found = None;
    for line in text.lines() {
        let columns = line.split('|').map(str::trim).collect::<Vec<_>>();
        let ["", id, scope, decision, ..] = columns.as_slice() else {
            continue;
        };
        if *scope != project || *decision != cell {
            continue;
        }
        let number = id
            .strip_prefix("D-")
            .and_then(|id| id.parse().ok())
            .filter(|id| *id > 0)
            .ok_or("go-publish: invalid decision ID")?;
        if found.replace(number).is_some()
            || text
                .lines()
                .filter(|line| line.starts_with(&format!("| {id} |")))
                .count()
                != 1
            || !go_statement::statement(decision)
                .and_then(|s| go_statement::binding(s, &e.repo))
                .is_some_and(|(pr, head)| pr == e.pr && head == e.head)
        {
            return Err("go-publish: protected GO is ambiguous or has the wrong binding".into());
        }
    }
    Ok(found)
}

/// Bind the publication branch to the snapshot and exact row it introduces.
fn row_branch(decision: u64, pr: u64, tip: &str, row: &str) -> String {
    let digest = format!("{:x}", Sha256::digest(format!("{tip}\n{row}")));
    format!("land/computed-d{decision}-go-{pr}-{}", &digest[..16])
}

#[path = "go_publish_stale.rs"]
mod stale_rows;

/// Reuse an outstanding row PR only if its commit adds exactly the intended row.
#[allow(clippy::too_many_arguments)]
fn publish_row(
    f: &Finish,
    host: &mut dyn Host,
    data_slug: &str,
    branch: &str,
    decision: u64,
    tip: &str,
    text: &str,
    table_row: &str,
    revalidate: &mut dyn FnMut(&mut dyn Host) -> Result<(), String>,
) -> Result<u64, String> {
    let reference = format!("refs/heads/{branch}");
    let listing = git::out(&f.data_repo, &["ls-remote", "origin", &reference])?;
    if let Some((head, _)) = listing.split_once('\t') {
        git::out(&f.data_repo, &["fetch", "--quiet", "origin", head])?;
        let range = format!("{tip}..{head}");
        let paths = git::out(&f.data_repo, &["diff", "--name-only", &range])?;
        let raw = git::bytes(&f.data_repo, &["show", &format!("{head}:{DECISIONS_LOG}")])?;
        if stale_rows::row_fork(&f.data_repo, tip, head)?.is_none()
            || !git::is_ancestor(&f.data_repo, tip, head)?
            || paths != DECISIONS_LOG
            || raw != rows::insert_row(text, table_row)?.into_bytes()
        {
            return Err("go-publish: pending row branch differs from the computed row".into());
        }
        return finish::data::merge_pr_checked(
            f, host, data_slug, branch, decision, head, revalidate,
        );
    }
    finish::data::land_row(
        f,
        host,
        &finish::data::DataRow {
            slug: data_slug,
            branch,
            decision,
            table_row,
            line: None,
        },
        revalidate,
    )
}

#[cfg(test)]
#[path = "go_publish_tests.rs"]
mod tests;
