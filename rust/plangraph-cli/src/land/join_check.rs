//! `land-train join-check`: replay a linear batch onto the train head in a private scratch checkout and
//! run the entry-set checks on the combined tree, leaving the caller's repository untouched.
use super::cut_gate::resolve;
use super::git;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Maximum number of combined output lines returned when entry-set checks fail.
const TAIL_LINES: usize = 40;

/// Verification hook executed against the joined scratch checkout.
pub(super) trait Checks {
    /// Runs checks in `checkout` over the range `base..head` (train head to joined head).
    fn run(&self, checkout: &Path, base: &str, head: &str) -> Result<(), String>;
}

/// Runs `tools/ci_select.py entry-set --run` under an isolated Python interpreter in the scratch checkout.
pub(super) struct EntrySet<'a> {
    pub script: &'a Path,
    pub python: &'a dyn Fn() -> Command,
}

impl EntrySet<'_> {
    /// Builds the Python CLI arguments for `entry-set` on `base..head` in `checkout`.
    pub(super) fn argv(&self, checkout: &Path, base: &str, head: &str) -> Vec<String> {
        vec![
            "-I".into(),
            "-B".into(),
            self.script.to_string_lossy().into_owned(),
            "entry-set".into(),
            "--base".into(),
            base.into(),
            "--head".into(),
            head.into(),
            "--root".into(),
            checkout.to_string_lossy().into_owned(),
            "--run".into(),
        ]
    }
}

/// Strips caller `GIT_*` overrides so `ci_select.py` operates strictly on the scratch checkout.
fn isolate_git_env(cmd: &mut Command) {
    let mut keys: Vec<OsString> = std::env::vars_os().map(|(k, _)| k).collect();
    keys.extend(cmd.get_envs().map(|(k, _)| k.to_owned()));
    for k in keys {
        if k.to_string_lossy().starts_with("GIT_") {
            cmd.env_remove(k);
        }
    }
    cmd.env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_TERMINAL_PROMPT", "0");
}

impl Checks for EntrySet<'_> {
    fn run(&self, checkout: &Path, base: &str, head: &str) -> Result<(), String> {
        let mut cmd = (self.python)();
        isolate_git_env(&mut cmd);
        let out = cmd
            .args(self.argv(checkout, base, head))
            .current_dir(checkout)
            .output()
            .map_err(|e| format!("entry-set unavailable: {e}"))?;
        if out.status.success() {
            return Ok(());
        }
        let mut combined = String::from_utf8_lossy(&out.stdout).into_owned();
        if !combined.is_empty() && !combined.ends_with('\n') && !out.stderr.is_empty() {
            combined.push('\n');
        }
        combined.push_str(&String::from_utf8_lossy(&out.stderr));
        let lines: Vec<&str> = combined.lines().collect();
        if lines.is_empty() {
            return Err(format!("entry-set exited with {}", out.status));
        }
        let start = lines.len().saturating_sub(TAIL_LINES);
        Err(lines[start..].join("\n"))
    }
}

/// Cherry-picks `batch_base..batch_head` onto `train_head` in a private scratch checkout without `-x`, runs
/// `checks`, and returns the joined head sha. Never publishes objects or modifies `repo`.
pub(super) fn join(
    repo: &Path,
    train_head: &str,
    batch_base: &str,
    batch_head: &str,
    checks: &dyn Checks,
) -> Result<String, String> {
    let train_head = resolve(repo, train_head)?;
    let batch_base = resolve(repo, batch_base)?;
    let batch_head = resolve(repo, batch_head)?;
    let range = format!("{batch_base}..{batch_head}");
    let commits = git::commits(repo, &range)?;
    if commits.is_empty() {
        return Err(format!("join refused: no commits in {range}"));
    }
    let merges = git::out(repo, &["rev-list", "--merges", "--reverse", &range])?;
    if let Some(sha) = merges.lines().next() {
        return Err(format!(
            "join refused: {sha} is a merge commit; cherry-pick needs a linear batch"
        ));
    }
    let checkout = git::Checkout::new(repo, &train_head)?;
    for sha in &commits {
        let out = git::run(checkout.path(), None, &["cherry-pick", sha])?;
        if !out.status.success() {
            return Err(cherry_pick_failure(checkout.path(), sha, &out.stderr));
        }
    }
    let joined_head = git::out(checkout.path(), &["rev-parse", "HEAD"])?;
    checks
        .run(checkout.path(), &train_head, &joined_head)
        .map_err(|output| {
            format!("join refused: checks failed on the train head plus the batch:\n{output}")
        })?;
    Ok(joined_head)
}

/// Collects sorted conflicting paths (or the first stderr line when none are unmerged) and aborts the pick.
fn cherry_pick_failure(checkout: &Path, sha: &str, stderr: &[u8]) -> String {
    let unmerged = git::out(
        checkout,
        &[
            "-c",
            "core.quotePath=false",
            "diff",
            "--name-only",
            "--diff-filter=U",
        ],
    )
    .unwrap_or_default();
    let mut files: Vec<&str> = unmerged.lines().filter(|l| !l.is_empty()).collect();
    files.sort_unstable();
    files.dedup();
    let _ = git::run(checkout, None, &["cherry-pick", "--abort"]);
    if files.is_empty() {
        let text = String::from_utf8_lossy(stderr);
        let first = text
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("cherry-pick failed");
        return first.to_owned();
    }
    format!(
        "join refused: {sha} conflicts with the train head in: {}",
        files.join(", ")
    )
}

fn short(sha: &str) -> &str {
    sha.get(..12).unwrap_or(sha)
}

/// `join-check --repo DIR --train-head REV --batch-base REV --batch-head REV`.
/// Checks out `train-head` scripts in a separate temp dir outside the join checkout so batch edits
/// cannot alter `tools/ci_select.py` or the helper tools it loads.
pub fn run_cli(
    flags: &BTreeMap<String, String>,
    python: &dyn Fn() -> Command,
) -> Result<Vec<String>, String> {
    const CMD: &str = "join-check";
    let need = |k: &str| {
        flags
            .get(k)
            .cloned()
            .ok_or_else(|| format!("{CMD}: missing --{k}"))
    };
    let repo = PathBuf::from(need("repo")?);
    let train_rev = need("train-head")?;
    let batch_base_rev = need("batch-base")?;
    let batch_head_rev = need("batch-head")?;
    let train_head = resolve(&repo, &train_rev)?;
    let batch_base = resolve(&repo, &batch_base_rev)?;
    let batch_head = resolve(&repo, &batch_head_rev)?;
    let count = git::commits(&repo, &format!("{batch_base}..{batch_head}"))?.len();
    let train_scripts = git::Checkout::new(&repo, &train_head)?;
    let script = train_scripts.path().join("tools/ci_select.py");
    if !script.is_file() {
        return Err(format!(
            "{CMD}: tools/ci_select.py not found in train head {train_head}"
        ));
    }
    let checks = EntrySet {
        script: &script,
        python,
    };
    let joined = join(&repo, &train_head, &batch_base, &batch_head, &checks)?;
    Ok(vec![format!(
        "join ok: {count} commits applied on {}, joined head {}, checks passed",
        short(&train_head),
        short(&joined),
    )])
}
