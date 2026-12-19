//! Resolve the gate from the checkout selector and the committed merge-base tree.

use super::{owned, selector, step, Result, Step};
use pg_worker_core::{check_role::CI_POLICY_SOURCE, git::git};
use std::{fs, io::ErrorKind, path::Path};
use tempfile::TempDir;

pub(super) const SELECTOR: &str = "tools/ci_select.py";
const DECLARATION: &str = ".plangraph/fast-checks";
const NO_GATE: &str = "selector=none\nWARNING: no tools/ci_select.py or .plangraph/fast-checks on the base; only git diff --check ran; the repository's CI judges the pull request\n";

pub(super) enum Gate {
    Selector,
    Declared(String),
    None,
}

pub(super) struct Plan {
    pub selection: String,
    pub steps: Vec<Step>,
    pub _scratch: Option<TempDir>,
}

pub(super) fn inputs(
    root: &Path,
    base: &str,
    explicit_paths: Option<Vec<String>>,
    dry: bool,
) -> Result<(Gate, Vec<String>)> {
    if explicit_paths.is_some() && !dry {
        return Err(
            "--files is only supported with --plan; execution always checks the real diff".into(),
        );
    }
    let (gate, pinned_base) = resolve(root, base)?;
    let paths = match explicit_paths {
        Some(paths) => paths,
        None => {
            let merge_base = match pinned_base {
                Some(merge_base) => merge_base,
                None => merge_base(root, base)?,
            };
            owned::diff_paths(root, &merge_base)?
        }
    };
    Ok((gate, paths))
}

/// Whether `head` carries the selector, so its check builds with cargo and needs a pool slot.
pub(super) fn selector_at(root: &Path, head: &str) -> Result<bool> {
    git(
        root,
        &[
            "ls-tree",
            "--name-only",
            head,
            "--",
            SELECTOR,
            CI_POLICY_SOURCE,
        ],
    )
    .map(|listed| !listed.trim().is_empty())
    .map_err(|error| error.to_string())
}

fn merge_base(root: &Path, base: &str) -> Result<String> {
    git(root, &["merge-base", "--", base, "HEAD"]).map_err(|error| error.to_string())
}

fn resolve(root: &Path, base: &str) -> Result<(Gate, Option<String>)> {
    for path in [CI_POLICY_SOURCE, SELECTOR] {
        match fs::symlink_metadata(root.join(path)) {
            Ok(_) => return Ok((Gate::Selector, None)),
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {}
            Err(error) => return Err(format!("cannot inspect {path}: {error}")),
        }
    }

    let merge_base = merge_base(root, base)
        .map_err(|error| format!("cannot resolve base {base} to choose the gate: {error}"))?;
    let entries = git(
        root,
        &[
            "ls-tree",
            "--full-tree",
            &merge_base,
            "--",
            SELECTOR,
            CI_POLICY_SOURCE,
            DECLARATION,
        ],
    )
    .map_err(|error| error.to_string())?;
    // Both paths are literal ASCII. An empty match is distinct from a failed tree lookup.
    let entry = |path| {
        entries.lines().find_map(|line| {
            let (object, name) = line.split_once('\t')?;
            (name == path).then_some(object)
        })
    };
    let gate = if entry(SELECTOR).is_some() || entry(CI_POLICY_SOURCE).is_some() {
        Gate::Selector
    } else if let Some(object) = entry(DECLARATION) {
        let oid = object.strip_prefix("100755 blob ").ok_or_else(|| {
            format!("{DECLARATION} at {merge_base} must be an executable Git blob")
        })?;
        Gate::Declared(oid.into())
    } else {
        Gate::None
    };
    Ok((gate, Some(merge_base)))
}

/// Full selection is tied to the checked-out train, including its owned detached checkout.
pub(super) fn require_train(root: &Path) -> Result<()> {
    let eligible = |name: &str| {
        ["batch/", "train/", "land/train-"].iter().any(|prefix| {
            name.strip_prefix(prefix)
                .is_some_and(|suffix| !suffix.is_empty())
        })
    };
    let branch = git(root, &["branch", "--show-current"]).map_err(|e| e.to_string())?;
    let owned_train = branch.is_empty()
        && std::env::var_os(owned::RESULTS_ENV).is_some()
        && git(
            root,
            &[
                "for-each-ref",
                "--points-at",
                "HEAD",
                "--format=%(refname:short)",
                "refs/heads",
            ],
        )
        .is_ok_and(|refs| refs.lines().any(eligible));
    if eligible(&branch) || owned_train {
        Ok(())
    } else {
        Err(format!("full_run_only_for_a_train: expected batch/*, train/* or land/train-*; HEAD branch is {branch:?}"))
    }
}

impl Gate {
    pub(super) fn plan(
        &self,
        root: &Path,
        base: &str,
        paths: &[String],
        train: bool,
    ) -> Result<Plan> {
        let (selection, steps, scratch) = match self {
            Self::Selector => {
                let (selection, mut steps) = selector::plan(root, base, paths, train)?;
                steps.splice(0..0, super::nextest::step_for(root, &selection, paths));
                (selection, steps, None)
            }
            Self::Declared(oid) => {
                let (step, scratch) = declared_step(root, base, oid)?;
                ("selector=repository\n".into(), vec![step], Some(scratch))
            }
            Self::None => (NO_GATE.into(), vec![diff_step(base)], None),
        };
        Ok(Plan {
            selection,
            steps,
            _scratch: scratch,
        })
    }
}

pub(super) fn diff_step(base: &str) -> Step {
    step("diff-check", &["git", "diff", "--check", base])
}

#[cfg(unix)]
fn declared_step(root: &Path, base: &str, oid: &str) -> Result<(Step, TempDir)> {
    use std::os::unix::fs::PermissionsExt;

    let blob = pg_worker_core::git::git_bytes(root, &["cat-file", "blob", oid])
        .map_err(|error| error.to_string())?;
    let prepare = || -> std::io::Result<_> {
        let scratch = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()?;
        let path = scratch.path().canonicalize()?.join("repository-check");
        crate::atomic::write_executable(&path, &blob)?;
        Ok((path, scratch))
    };
    let (path, scratch) =
        prepare().map_err(|error| format!("cannot prepare {DECLARATION}: {error}"))?;
    let program = path.to_str().ok_or("non-UTF8 repository-check path")?;
    Ok((step("repository-check", &[program, base]), scratch))
}

#[cfg(not(unix))]
fn declared_step(_root: &Path, _base: &str, _oid: &str) -> Result<(Step, TempDir)> {
    Err(format!("{DECLARATION} requires Unix executable support"))
}
