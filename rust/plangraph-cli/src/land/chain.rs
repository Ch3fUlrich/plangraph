//! First-parent train validation shared by the push gate and replay.
use super::git;
use std::{collections::BTreeSet, path::Path};

pub(super) enum Step {
    Merge {
        commit: String,
        parent: String,
    },
    Resolution {
        commit: String,
        parent: String,
        writer: String,
        harness: String,
    },
    /// The new `origin/main` merged into an open train (rule 3.63 (3)): a two-parent commit whose second
    /// parent is a first-parent commit of main. Replay recomputes it and records it for the remerge-diff review.
    Remerge {
        commit: String,
        parent: String,
        main: String,
    },
}

/// The ref the push gate and replay read as main.
pub(super) const MAIN_REF: &str = "refs/remotes/origin/main";

/// The object ID format required by the train chain and combination checks.
pub(super) fn full_sha(sha: &str) -> bool {
    sha.len() == 40
        && sha
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn resolver_subject(subject: &str) -> bool {
    let Some((number, action)) = subject
        .strip_prefix("Train ")
        .and_then(|subject| subject.split_once(": "))
    else {
        return false;
    };
    !number.is_empty()
        && number.bytes().all(|b| b.is_ascii_digit())
        && ["resolve", "drop"].iter().any(|verb| {
            action
                .strip_prefix(verb)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
        })
}

fn resolver(repo: &Path, commit: &str) -> Result<(String, String), String> {
    let fields = git::out(
        repo,
        &[
            "show",
            "-s",
            "--format=%s%x00%(trailers:key=Writer,valueonly,separator=%x1f)%x00%(trailers:key=Harness,valueonly,separator=%x1f)",
            commit,
        ],
    )?;
    let valid = |value: &str| !value.trim().is_empty() && !value.contains('\x1f');
    let split: Vec<&str> = fields.split('\0').collect();
    let [subject, writer, harness] = split.as_slice() else {
        return Err(format!(
            "chain: cannot read resolver attribution for {commit}"
        ));
    };
    if !resolver_subject(subject) {
        return Err(format!(
            "chain: train commit {commit} is an extra commit without resolver attribution"
        ));
    }
    for (name, value) in [("Writer", writer), ("Harness", harness)] {
        if !valid(value) {
            return Err(format!(
                "chain: train commit {commit} is an extra commit without a valid {name} trailer"
            ));
        }
    }
    Ok((writer.trim().into(), harness.trim().into()))
}

#[cfg(test)]
#[test]
fn resolver_diagnostic_names_the_offending_commit_and_trailer() {
    use super::build_tests::{g, Fx};

    let fixture = Fx::new();
    let repo = fixture.path();
    for (subject, trailers, missing) in [
        ("Train 9: resolve fixture", "Writer: codex", "Harness"),
        ("Train 9: drop fixture", "Harness: codex", "Writer"),
    ] {
        let message = format!("{subject}\n\n{trailers}");
        g(repo, &["commit", "--allow-empty", "-m", &message]);
        let head = g(repo, &["rev-parse", "HEAD"]);
        assert_eq!(
            resolver(repo, &head).unwrap_err(),
            format!(
                "chain: train commit {head} is an extra commit without a valid {missing} trailer"
            )
        );
    }
}

pub(super) fn validate(
    repo: &Path,
    base: &str,
    tip: &str,
    heads: &[&str],
    main: Option<&str>,
) -> Result<Vec<Step>, String> {
    if heads.is_empty()
        || ![base, tip]
            .into_iter()
            .chain(heads.iter().copied())
            .all(full_sha)
    {
        return Err("chain: train needs full lowercase base, head and part SHAs".into());
    }
    let history = git::out(
        repo,
        &[
            "rev-list",
            "--first-parent",
            "--reverse",
            "--parents",
            &format!("{base}..{tip}"),
        ],
    )?;
    let mut previous = base;
    let mut index = 0;
    let mut steps = Vec::new();
    let mut main_line: Option<BTreeSet<String>> = None;
    for line in history.lines() {
        let row: Vec<&str> = line.split_whitespace().collect();
        let step = match row.as_slice() {
            [commit, parent, landed]
                if *parent == previous && index == heads.len() && !heads.contains(landed) =>
            {
                // Only the remerge of main's own history is allowed; any other second parent could
                // bring in a commit that is neither a part nor landed.
                let Some(main) = main else {
                    return Err(format!(
                        "chain: train parent {} is outside its manifest",
                        &landed[..12]
                    ));
                };
                if main_line.is_none() {
                    let line = git::out(repo, &["rev-list", "--first-parent", main])?;
                    main_line = Some(line.lines().map(str::to_owned).collect());
                }
                if !main_line.as_ref().is_some_and(|l| l.contains(*landed))
                    || git::is_ancestor(repo, landed, previous)?
                {
                    return Err(format!(
                        "chain: train parent {} is outside its manifest and is not new first-parent history of main",
                        &landed[..12]
                    ));
                }
                Step::Remerge {
                    commit: (*commit).into(),
                    parent: (*parent).into(),
                    main: (*landed).into(),
                }
            }
            [commit, parent, part] if *parent == previous => {
                if !heads.contains(part) {
                    return Err(format!(
                        "chain: train parent {} is outside its manifest",
                        &part[..12]
                    ));
                }
                if heads.get(index) != Some(part) {
                    return Err(format!(
                        "chain: train parent {} is out of manifest order",
                        &part[..12]
                    ));
                }
                index += 1;
                Step::Merge {
                    commit: (*commit).into(),
                    parent: (*parent).into(),
                }
            }
            [commit, parent] if *parent == previous => {
                let (writer, harness) = resolver(repo, commit)?;
                Step::Resolution {
                    commit: (*commit).into(),
                    parent: (*parent).into(),
                    writer,
                    harness,
                }
            }
            _ => {
                return Err(format!(
                    "chain: train commit does not extend its first-parent predecessor: {line}"
                ))
            }
        };
        previous = row[0];
        steps.push(step);
    }
    if index != heads.len() || previous != tip {
        return Err(format!(
            "chain: train has {index} merges, its manifest has {} parts",
            heads.len()
        ));
    }
    Ok(steps)
}

/// The commit the train's first-parent chain leaves main at. The merge-base cannot serve: after a remerge
/// of the new main the train contains main, so its merge-base with main is main itself.
fn train_base(repo: &Path, tip: &str) -> Result<String, String> {
    let unavailable = |_| "train base unavailable (no origin/main first-parent base)".to_owned();
    let own = git::out(
        repo,
        &["rev-list", "--first-parent", tip, "--not", MAIN_REF],
    )
    .map_err(unavailable)?;
    let Some(last) = own.lines().last() else {
        return Ok(tip.to_owned());
    };
    git::out(repo, &["rev-parse", &format!("{last}^")]).map_err(unavailable)
}

/// Validate the first-parent push and prove new workflow jobs on their original source heads.
pub(super) fn check_push(repo: &Path, tip: &str, manifest: &Path) -> Result<Vec<String>, String> {
    let invalid =
        "train push heads file must name its land/train-* branch in the shared Git directory";
    let directory = super::push::manifest_dir(repo)?
        .canonicalize()
        .map_err(|_| invalid)?;
    let manifest = manifest.canonicalize().map_err(|err| err.to_string())?;
    let relative = manifest.strip_prefix(directory).map_err(|_| invalid)?;
    let relative = relative
        .to_str()
        .ok_or(invalid)?
        .replace(std::path::MAIN_SEPARATOR, "/");
    let branch = relative
        .strip_suffix(".heads")
        .filter(|branch| super::push::is_train_branch(branch))
        .ok_or(invalid)?;
    if git::out(
        repo,
        &["rev-parse", "--verify", &format!("refs/heads/{branch}")],
    )? != tip
    {
        return Err("train push heads file does not bind the exact local branch and head".into());
    }
    check_push_to(repo, tip, &manifest, branch)
}

/// Bind prior CI to the actual destination supplied by Git's hook, irrespective of the heads file name.
pub(super) fn check_push_to(
    repo: &Path,
    tip: &str,
    manifest: &Path,
    branch: &str,
) -> Result<Vec<String>, String> {
    if !super::push::is_train_branch(branch) {
        return Err("train push requires a land/train-* destination branch".into());
    }
    git::out(repo, &["check-ref-format", &format!("refs/heads/{branch}")])?;
    let proofs = check_push_chain(repo, tip, manifest)?;
    super::prior_ci::require(repo, branch, tip)?;
    Ok(proofs)
}

/// Check the train's ordered heads and required new workflow-job proofs.
pub(super) fn check_push_chain(
    repo: &Path,
    tip: &str,
    manifest: &Path,
) -> Result<Vec<String>, String> {
    check_push_chain_with(repo, tip, manifest, super::new_ci_jobs::check)
}

/// Validate Git ancestry and use the original part heads as the workflow proof inputs.
pub(super) fn check_push_chain_with(
    repo: &Path,
    tip: &str,
    manifest: &Path,
    check_jobs: impl FnOnce(&Path, &str, &str, &[&str]) -> Result<Vec<String>, String>,
) -> Result<Vec<String>, String> {
    let manifest = std::fs::read_to_string(manifest)
        .map_err(|err| format!("train manifest unavailable: {err}"))?;
    let heads: Vec<&str> = manifest
        .lines()
        .map(|line| line.split('#').next().unwrap_or("").trim())
        .filter(|line| !line.is_empty())
        .collect();
    if !full_sha(tip) {
        return Err("train head must be a full lowercase SHA".into());
    }
    let base = train_base(repo, tip)?;
    let steps = validate(repo, &base, tip, &heads, Some(MAIN_REF))?;
    let workflow_base = git::out(repo, &["merge-base", tip, MAIN_REF])?;
    let mut original = super::delivery::source_heads(repo, tip)?;
    // Earlier remerges may lack a new receipt. Only a verified main remerge
    // preserves every part of the predecessor train.
    for step in steps.iter().rev() {
        let Step::Remerge { parent, .. } = step else {
            break;
        };
        if original.is_some() {
            break;
        }
        original = super::delivery::source_heads(repo, parent)?;
    }
    let sources = match &original {
        Some(heads) => heads.iter().map(String::as_str).collect(),
        None => heads,
    };
    check_jobs(repo, &workflow_base, tip, &sources)
}

#[cfg(test)]
#[test]
fn train_push_accepts_a_clean_remerge_of_main_after_another_train_lands() {
    use super::build_tests::{g, part, Fx};

    let fixture = Fx::new();
    let repo = fixture.path();
    let base = fixture.base();
    let head = fixture.commit(&base, "part.txt", "part");
    let manifest = super::build::build(&fixture.input(vec![part(1, &head, None)], "", None))
        .unwrap()
        .manifest
        .unwrap();
    let main = fixture.commit(&base, "landed.txt", "landed");
    g(repo, &["update-ref", "refs/remotes/origin/main", &main]);
    g(repo, &["checkout", "--detach", &manifest.train_sha]);
    g(
        repo,
        &["merge", "--no-ff", "-m", "Merge the new main", &main],
    );
    let tip = g(repo, &["rev-parse", "HEAD"]);
    let order = repo.join(".git/test-train-order");
    std::fs::write(&order, &head).unwrap();
    check_push_chain(repo, &tip, &order).unwrap();
    assert!(check_push(repo, &tip, &order)
        .unwrap_err()
        .contains("must name"));
    let branch = "land/train-fixture";
    assert!(check_push_to(repo, &tip, &order, branch).is_ok());
    assert!(check_push_to(repo, &tip, &order, "lane/fixture").is_err());
    super::push::write_manifest(repo, branch, &manifest).unwrap();
    g(repo, &["update-ref", "refs/heads/land/train-fixture", &tip]);
    let canonical = super::push::manifest_path(repo, branch).unwrap();
    check_push(repo, &tip, &canonical).unwrap();

    let selection = [part(1, &head, None)];
    let next = super::train::Manifest {
        train_sha: tip.clone(),
        ..manifest.clone()
    };
    let delta = super::build::verify_manifest_with(repo, &next, &selection, &[], &[]).unwrap();
    assert_eq!(
        serde_json::to_value(&delta).unwrap()["remerges"][0]["parents"][1],
        main
    );
    std::fs::write(repo.join("extra.txt"), "unexpected").unwrap();
    g(repo, &["add", "extra.txt"]);
    g(repo, &["commit", "--amend", "--no-edit"]);
    let dirty = super::train::Manifest {
        train_sha: g(repo, &["rev-parse", "HEAD"]),
        ..manifest
    };
    let error = super::build::verify_manifest_with(repo, &dirty, &selection, &[], &[]).unwrap_err();
    assert!(error.contains("extra or missing edit"), "{error}");
    g(repo, &["update-ref", "refs/remotes/origin/main", &base]);
    assert!(check_push_chain(repo, &tip, &order).is_err());
}
