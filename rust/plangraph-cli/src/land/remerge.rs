//! Rebuild the remerge commit and preserve the train's original part receipts.
use super::{
    build::{self, base_date, Attrs, BuildResult},
    chain::{full_sha, MAIN_REF},
    cli::{adopted_from_log, bind_artifacts, read},
    git::{self, Checkout, Merged},
    train::{check_freeze, BuildOpen, Freeze, Manifest, PartIn},
};
use std::{collections::BTreeMap, path::Path};

/// Replay both sides of the change before moving the branch at its expected old head.
pub(super) fn run(flags: &BTreeMap<String, String>) -> Result<Vec<String>, String> {
    let need = |key: &str| flags.get(key).ok_or_else(|| format!("missing --{key}"));
    let repo = Path::new(need("repo")?);
    let manifest: Manifest = read(need("manifest")?)?;
    let parts: Vec<PartIn> = read(need("parts")?)?;
    let open: BuildOpen = read(need("open")?)?;
    let freeze: Freeze = read(need("freeze")?)?;
    let result: BuildResult = read(need("result")?)?;
    bind_artifacts(&open, &freeze, &manifest, &result)?;
    check_freeze(&open, &result.snapshot, &freeze)
        .map_err(|error| format!("freeze refused: {error:?}"))?;
    if freeze.selection != parts {
        return Err("freeze refused: the selection does not match the verifier".into());
    }
    let adopted = flags
        .get("resolution-log")
        .map(|path| adopted_from_log(path, &manifest.build))
        .transpose()?
        .unwrap_or_default();
    let protected = flags
        .get("protected")
        .map(|paths| paths.split(',').map(str::to_owned).collect::<Vec<_>>())
        .unwrap_or_default();
    build::verify_manifest_with(repo, &manifest, &parts, &adopted, &protected)?;
    build::verify_result(repo, &manifest.base, &result, Some(&manifest))?;

    let branch = need("branch")?;
    super::push::manifest_path(repo, branch)?;
    let main = need("main")?;
    if !full_sha(main) || git::out(repo, &["rev-parse", "--verify", MAIN_REF])? != *main {
        return Err(format!("remerge: {main} no longer matches {MAIN_REF}"));
    }
    if !git::is_ancestor(repo, &manifest.base, main)? {
        return Err("remerge: main has left the train's base history".into());
    }
    if git::is_ancestor(repo, main, &manifest.train_sha)? {
        return Err(format!("remerge: train already contains {main}"));
    }
    let check = Checkout::new(repo, &manifest.train_sha)?;
    let attrs = Attrs::new(&manifest.policy.attributes)?;
    let date = base_date(repo, main)?;
    let message = format!("Merge main {} into train {}", &main[..12], manifest.build);
    let Merged::Clean { commit, .. } =
        git::merge(check.path(), Some(&attrs.path), main, &message, &date)?
    else {
        return Err(format!(
            "remerge: train {} conflicts with main {main}",
            manifest.build
        ));
    };

    let mut next = manifest.clone();
    next.train_sha = commit;
    let hold = format!("refs/land/remerge/{}", next.train_sha);
    check.adopt_new(&next.train_sha, &hold)?;
    let published = (|| {
        build::verify_manifest_with(repo, &next, &parts, &adopted, &protected)?;
        publish(
            repo,
            &next,
            branch,
            &manifest.train_sha,
            main,
            Path::new(need("out")?),
        )
    })();
    if let Err(error) = git::delete_owned_ref(repo, &hold, &next.train_sha) {
        eprintln!("remerge: cannot release {hold}: {error}");
    }
    published?;
    Ok(vec![format!(
        "branch {branch} head {} main {main}",
        next.train_sha
    )])
}

/// Save the proof before publishing the new head and keep an existing proof intact.
fn publish(
    repo: &Path,
    manifest: &Manifest,
    branch: &str,
    old: &str,
    main: &str,
    out: &Path,
) -> Result<(), String> {
    let dir = out
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
    serde_json::to_writer_pretty(&mut file, manifest).map_err(|e| e.to_string())?;
    file.persist_noclobber(out)
        .map_err(|e| format!("{}: {e}", out.display()))?;
    let reference = format!("refs/heads/{branch}");
    let moved = (|| {
        if git::out(repo, &["rev-parse", "--verify", MAIN_REF])? != main {
            return Err("remerge: main moved before publication".into());
        }
        super::delivery::record(repo, manifest)?;
        git::out(repo, &["update-ref", &reference, &manifest.train_sha, old])
    })();
    if let Err(error) = moved {
        if let Err(cleanup) = std::fs::remove_file(out) {
            return Err(format!(
                "{error}; cannot remove {}: {cleanup}",
                out.display()
            ));
        }
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::land::{
        build_tests::{g, part, Fx},
        git::POLICY_VERSION,
    };

    #[test]
    fn remerge_advances_an_open_train_and_preserves_the_proof_inputs() {
        let fixture = Fx::new();
        let repo = fixture.path();
        let base = fixture.base();
        let first_part = fixture.commit(&base, "a.txt", "first\n");
        let second_part = fixture.commit(&base, "b.txt", "second\n");
        let first = build::build(&fixture.input(vec![part(1, &first_part, None)], "", None))
            .unwrap()
            .manifest
            .unwrap();
        let second_parts = vec![part(2, &second_part, None)];
        let second = build::build(&fixture.input(second_parts.clone(), "", None)).unwrap();
        let manifest = second.manifest.unwrap();
        let branch = "land/train-second";
        build::publish(repo, branch, &manifest).unwrap();

        g(
            repo,
            &[
                "merge",
                "--no-ff",
                "-m",
                "Land first train",
                &first.train_sha,
            ],
        );
        let main = g(repo, &["rev-parse", "HEAD"]);
        g(repo, &["update-ref", MAIN_REF, &main]);
        let open = BuildOpen {
            build: manifest.build.clone(),
            policy_version: POLICY_VERSION.into(),
            base: base.clone(),
            grant_digest: "fixture".into(),
            snapshot_position: 1,
        };
        let freeze = Freeze {
            policy_version: POLICY_VERSION.into(),
            base,
            grant_digest: open.grant_digest.clone(),
            selection: second_parts.clone(),
        };
        let artifacts = tempfile::tempdir().unwrap();
        let mut flags = BTreeMap::from([
            ("repo".into(), repo.display().to_string()),
            ("branch".into(), branch.into()),
            ("main".into(), main.clone()),
        ]);
        for (name, data) in [
            ("manifest", serde_json::to_vec(&manifest).unwrap()),
            ("parts", serde_json::to_vec(&second_parts).unwrap()),
            ("open", serde_json::to_vec(&open).unwrap()),
            ("freeze", serde_json::to_vec(&freeze).unwrap()),
            ("result", serde_json::to_vec(&second.result).unwrap()),
        ] {
            let path = artifacts.path().join(name);
            std::fs::write(&path, data).unwrap();
            flags.insert(name.into(), path.display().to_string());
        }
        let out = artifacts.path().join("next");
        flags.insert("out".into(), out.display().to_string());
        let args: Vec<String> = std::iter::once("remerge".into())
            .chain(
                flags
                    .iter()
                    .flat_map(|(key, value)| [format!("--{key}"), value.clone()]),
            )
            .collect();
        assert_eq!(crate::land::cli::run(repo, &args), 0);
        let next: Manifest = read(flags.get("out").unwrap()).unwrap();
        assert_eq!(g(repo, &["rev-parse", branch]), next.train_sha);
        assert_eq!(g(repo, &["rev-parse", &format!("{branch}^2")]), main);
        assert_ne!(next.train_sha, manifest.train_sha);
        assert_eq!(
            super::super::delivery::source_heads(repo, &next.train_sha).unwrap(),
            Some(vec![second_part]),
        );
        assert_eq!(
            Manifest {
                train_sha: manifest.train_sha.clone(),
                ..next.clone()
            },
            manifest
        );

        let unused = artifacts.path().join("unused");
        flags.insert("out".into(), unused.display().to_string());
        assert!(run(&flags).is_err());
        assert!(!unused.exists());
        assert_eq!(g(repo, &["rev-parse", branch]), next.train_sha);
        assert!(g(repo, &["for-each-ref", "refs/land/remerge/"]).is_empty());
    }
}
