//! Writer families of a commit range, read from its `Writer`/`Hand-Edit` trailers: the one
//! exclusion set every review of that range must avoid (rule 3.58 (1)). Shared by
//! `plangraph review` and the native writer's in-session review.
use crate::git::git_bytes;
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};
use std::ffi::OsStr;
use std::io::{Seek, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

type GitLogReader<'a> = dyn Fn(&[&str]) -> Result<Vec<u8>, String> + 'a;

/// Private interpreter admission saved by the native writer's owning supervisor.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewPython {
    pub program: PathBuf,
    pub checkout: PathBuf,
    pub roots: Vec<PathBuf>,
    pub supervisor_override: bool,
    executable: PathBuf,
    modified: std::time::SystemTime,
    size: u64,
}

impl ReviewPython {
    /// Read and revalidate an interpreter pin from private supervisor state.
    pub fn from_saved(value: &Value) -> Result<Self, String> {
        let pin: Self =
            serde_json::from_value(value.clone()).map_err(|_| "malformed saved interpreter pin")?;
        pin.revalidate()?;
        Ok(pin)
    }

    /// Verify a venv entry without dereferencing its invocation path.
    pub fn admit(
        program: PathBuf,
        checkout: PathBuf,
        roots: Vec<PathBuf>,
        supervisor_override: bool,
    ) -> Result<Self, String> {
        if !program.is_absolute()
            || !program
                .parent()
                .and_then(Path::parent)
                .is_some_and(|venv| venv.join("pyvenv.cfg").is_file())
            || !checkout.is_absolute()
            || !checkout.is_dir()
            || roots
                .iter()
                .any(|root| !root.is_absolute() || !root.is_dir())
            || std::env::join_paths(&roots).is_err()
        {
            return Err("expected an absolute managed virtual environment and import roots".into());
        }
        let executable = program.canonicalize().map_err(|error| error.to_string())?;
        let metadata = executable.metadata().map_err(|error| error.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o111 == 0 {
                return Err("virtual environment interpreter is not executable".into());
            }
        }
        if !metadata.is_file() {
            return Err("virtual environment interpreter is not a file".into());
        }
        Ok(Self {
            program,
            checkout,
            roots,
            supervisor_override,
            executable,
            modified: metadata.modified().map_err(|error| error.to_string())?,
            size: metadata.len(),
        })
    }

    /// Refuse a saved interpreter whose executable has changed since admission.
    pub fn revalidate(&self) -> Result<(), String> {
        let current = Self::admit(
            self.program.clone(),
            self.checkout.clone(),
            self.roots.clone(),
            self.supervisor_override,
        )?;
        if current.executable != self.executable
            || current.modified != self.modified
            || current.size != self.size
        {
            return Err("saved virtual environment interpreter changed".into());
        }
        Ok(())
    }

    /// Build the one invocation used for route, spawn and review helpers.
    pub fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        self.apply(&mut command);
        command.args(["-P", "-s"]).current_dir(&self.checkout);
        command
    }

    /// Pass the admitted interpreter and roots to children without ambient Python settings.
    pub fn apply(&self, command: &mut Command) {
        let roots = std::env::join_paths(&self.roots).expect("validated import roots");
        apply_python_env(command, self.program.as_os_str(), &roots);
    }
}

/// Reapply the admitted environment only for a native worker's inherited interpreter.
pub fn inherited_python_env(command: &mut Command, program: &OsStr) -> bool {
    let Some(roots) = std::env::var_os("PG_SPAWND_PYTHON_ROOTS") else {
        return false;
    };
    if !Path::new(program).is_absolute()
        || std::env::var_os("PG_SPAWND_PYTHON").as_deref() != Some(program)
    {
        return false;
    }
    apply_python_env(command, program, &roots);
    true
}

/// Prevent Python startup or import overrides from replacing the admitted environment.
fn apply_python_env(command: &mut Command, program: &OsStr, roots: &OsStr) {
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("PYTHON") {
            command.env_remove(key);
        }
    }
    command
        .env("PG_SPAWND_PYTHON", program)
        .env("PG_SPAWND_PYTHON_ROOTS", roots)
        .env("PYTHONPATH", roots);
}

/// Python interpreter command shared by every adapter to the Python helpers.
/// `src_root` (a checkout holding `src/plangraph`) is put on `PYTHONPATH` when it exists.
pub fn python_command(src_root: Option<&Path>) -> Command {
    let mut cmd = Command::new(
        std::env::var_os("PG_SPAWND_PYTHON")
            .unwrap_or_else(|| if cfg!(windows) { "python" } else { "python3" }.into()),
    );
    if let Some(src) = src_root
        .map(|root| root.join("src"))
        .filter(|s| s.join("plangraph").is_dir())
    {
        let sep = if cfg!(windows) { ";" } else { ":" };
        let existing = std::env::var("PYTHONPATH").unwrap_or_default();
        let joined = if existing.is_empty() {
            src.display().to_string()
        } else {
            format!("{}{sep}{existing}", src.display())
        };
        cmd.env("PYTHONPATH", joined);
    }
    cmd
}

/// Run `code` with `python`, feeding `payload` on stdin; returns stdout. `what` names the
/// helper in refusals.
fn run_python(
    python: &dyn Fn() -> Command,
    code: &str,
    payload: Vec<u8>,
    what: &str,
) -> Result<Vec<u8>, String> {
    let mut stdin =
        tempfile::tempfile().map_err(|error| format!("refused: {what} stdin: {error}"))?;
    stdin
        .write_all(&payload)
        .and_then(|_| stdin.rewind())
        .map_err(|error| format!("refused: {what} stdin: {error}"))?;
    let mut command = python();
    command.args(["-c", code]).stdin(Stdio::from(stdin));
    let deadline = Instant::now() + Duration::from_secs(30);
    let out = crate::host_command::capture_with_stdin(&mut command, deadline)
        .map_err(|error| format!("refused: {what} failed: {error}"))?;
    if !out.status.success() {
        let diagnostic = crate::redact::redact(String::from_utf8_lossy(&out.stderr).trim());
        return Err(format!(
            "refused: {what} failed ({}): {diagnostic}",
            out.status
        ));
    }
    Ok(out.stdout)
}

#[cfg(unix)]
#[test]
fn failed_review_helper_retains_redacted_stderr() {
    let helper = || {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "echo 'ImportError: missing fixture module' >&2; echo 'API_TOKEN=fixture_token_value' >&2; exit 2"]);
        command
    };
    let error = run_python(&helper, "", Vec::new(), "family table").unwrap_err();
    assert!(
        error.contains("ImportError: missing fixture module"),
        "{error}"
    );
    assert!(error.contains("API_TOKEN=[REDACTED]"), "{error}");
    assert!(!error.contains("fixture_token_value"), "{error}");
}

/// Probe the same family and brief helpers used during live review on empty fixture data.
pub fn probe_review_helpers(python: &dyn Fn() -> Command) -> Result<(), String> {
    resolve_families(&BTreeSet::new(), python)?;
    keeper_family_table(&[], python)?;
    render_review_brief(&serde_json::json!({}), "", python)?;
    Ok(())
}

/// The versioned review brief (`plangraph.review.prompt.render_brief("review", context,
/// rules=rules)`): its fixed prefix, then `rules`, then the item-context block for the fields
/// `context` names.
pub fn render_review_brief(
    context: &Value,
    rules: &str,
    python: &dyn Fn() -> Command,
) -> Result<String, String> {
    const CODE: &str = "import json, sys; from plangraph.review.prompt import render_brief; a = json.load(sys.stdin); sys.stdout.write(render_brief('review', a['context'], rules=a['rules']))";
    let payload = serde_json::to_vec(&serde_json::json!({"context": context, "rules": rules}))
        .map_err(|e| format!("serialize brief context: {e}"))?;
    let out = run_python(python, CODE, payload, "review brief")?;
    String::from_utf8(out).map_err(|e| format!("refused: review brief output: {e}"))
}

/// Map each text to its model family through `plangraph.review.family.model_family`,
/// the one name-to-family table; `None` means unknown or ambiguous.
fn resolve_families(
    texts: &BTreeSet<String>,
    python: &dyn Fn() -> Command,
) -> Result<HashMap<String, Option<String>>, String> {
    const CODE: &str = "import json, sys; from plangraph.review.family import model_family; print(json.dumps({t: model_family(t) for t in json.load(sys.stdin)}))";
    let payload = serde_json::to_vec(&texts.iter().collect::<Vec<_>>())
        .map_err(|e| format!("serialize family texts: {e}"))?;
    let out = run_python(python, CODE, payload, "family table")?;
    let parsed: Value =
        serde_json::from_slice(&out).map_err(|e| format!("refused: family table output: {e}"))?;
    Ok(parsed
        .as_object()
        .map(|m| {
            m.iter()
                .map(|(k, v)| (k.clone(), v.as_str().map(str::to_owned)))
                .collect()
        })
        .unwrap_or_default())
}

fn is_non_family_hand_edit(value: &str) -> bool {
    let lower = value.trim().to_ascii_lowercase();
    lower.starts_with("changelog")
        || lower.starts_with("docs")
        || lower.starts_with("status")
        || lower.starts_with("rebase")
        || lower.starts_with("merge")
}

/// One commit's attribution strings, before they are mapped to families.
struct CommitText {
    sha: String,
    writers: Vec<String>,
    hand_edits: Vec<String>,
    fallback: Vec<String>,
    author: String,
    merge: bool,
}

fn short(sha: &str) -> &str {
    &sha[..12.min(sha.len())]
}

/// The keeper family of each name (`plangraph.planner.seats.seat_family`: claude and anthropic
/// are one, gpt and openai are one), keyed by the name as given. This is the one reader of the
/// keeper family table for callers that only hold family names (the router's GO row).
pub fn keeper_families(
    names: &[String],
    python: &dyn Fn() -> Command,
) -> Result<HashMap<String, String>, String> {
    Ok(keeper_family_table(names, python)?.canonical)
}

/// Canonical name lookup and the registered families, from the same keeper table.
#[derive(serde::Deserialize)]
pub struct KeeperFamilyTable {
    pub canonical: HashMap<String, String>,
    pub registered: BTreeSet<String>,
}

pub fn keeper_family_table(
    names: &[String],
    python: &dyn Fn() -> Command,
) -> Result<KeeperFamilyTable, String> {
    let code = "import json, sys\nfrom plangraph.planner.seats import seat_family\n\
                from plangraph.review.family import FAMILIES\n\
                print(json.dumps({'canonical': {n: seat_family(n) for n in json.load(sys.stdin)},\n\
                                  'registered': [family for _, family in FAMILIES]}))";
    let payload = serde_json::to_vec(names).map_err(|e| format!("refused: {e}"))?;
    let out = run_python(python, code, payload, "keeper family table")?;
    serde_json::from_slice(&out)
        .map_err(|e| format!("refused: keeper family table unreadable: {e}"))
}

/// Every writer family of `base..head`: the canonical families of the `Writer` and `Hand-Edit`
/// trailers of each commit, else of its other attribution lines and author. `leg_models` are
/// models that wrote without a trailer (a native writer's served model); their families join
/// the result and an unknown one is refused. `python` starts the interpreter that holds
/// `plangraph.review.family`. This is the one reader of the review exclusion set.
pub fn writer_families(
    repo: &Path,
    base_sha: &str,
    head_sha: &str,
    leg_models: &[&str],
    python: &dyn Fn() -> Command,
) -> Result<Vec<String>, String> {
    let read = commit_families(repo, base_sha, head_sha, leg_models, python)?;
    let all: BTreeSet<String> = read
        .models
        .into_iter()
        .chain(
            read.per_commit
                .into_iter()
                .flat_map(|(_, families)| families),
        )
        .collect();
    Ok(all.into_iter().collect())
}

/// The writer families of every commit of a range, one set per commit (log order), and the
/// families of the `leg_models`.
pub struct RangeFamilies {
    pub per_commit: Vec<(String, BTreeSet<String>)>,
    pub models: BTreeSet<String>,
}

/// Per-commit form of [`writer_families`]: the same reading rules, kept per commit so a review can
/// give each writer-family group its own seat. A merge with ordinary commits around it, or a commit
/// with nothing resolvable, has an empty set; a range where nothing resolves at all is refused here, once, for every caller.
pub fn commit_families(
    repo: &Path,
    base_sha: &str,
    head_sha: &str,
    leg_models: &[&str],
    python: &dyn Fn() -> Command,
) -> Result<RangeFamilies, String> {
    let range = format!("{base_sha}..{head_sha}");
    let attribution = read_commit_families(&[&range], leg_models, python, &|args| {
        git_bytes(repo, args).map_err(|e| e.to_string())
    })?;
    if attribution.per_commit.is_empty() {
        return Err(format!(
            "refused: no commits found in {}..{}",
            short(base_sha),
            short(head_sha)
        ));
    }
    if attribution.models.is_empty()
        && attribution
            .per_commit
            .iter()
            .all(|(_, families)| families.is_empty())
    {
        return Err(format!(
            "refused: could not determine any writer family from trailers/authors in {}..{}",
            short(base_sha),
            short(head_sha)
        ));
    }
    Ok(attribution)
}

/// Attribute the named commits through the caller's replay Git reader.
/// Mechanical merges may have no writer family.
pub fn delta_commit_families(
    commits: &[String],
    python: &dyn Fn() -> Command,
    read_log: &GitLogReader<'_>,
) -> Result<RangeFamilies, String> {
    if commits.is_empty()
        || commits
            .iter()
            .any(|sha| sha.len() != 40 || !sha.bytes().all(|byte| byte.is_ascii_hexdigit()))
    {
        return Err("refused: train delta must name full commit SHAs".into());
    }
    let mut revs = vec!["--no-walk"];
    revs.extend(commits.iter().map(String::as_str));
    revs.push("--");
    read_commit_families(&revs, &[], python, read_log)
}

fn read_commit_families(
    revs: &[&str],
    leg_models: &[&str],
    python: &dyn Fn() -> Command,
    read_log: &GitLogReader<'_>,
) -> Result<RangeFamilies, String> {
    // Merge commits are read too: their Writer trailers name who resolved the merge.
    let format = "--format=%H%n%P%n%an%n%ae%n%(trailers:separator=%x0a)";
    let mut args = vec!["log", "-z", format];
    args.extend_from_slice(revs);
    let raw = read_log(&args)?;
    if raw.is_empty() {
        return Ok(RangeFamilies {
            per_commit: Vec::new(),
            models: BTreeSet::new(),
        });
    }

    let mut commits = Vec::new();
    for chunk in raw.split(|&b| b == 0).filter(|c| !c.is_empty()) {
        let text = String::from_utf8_lossy(chunk);
        let mut lines = text.splitn(5, '\n');
        let sha = lines.next().unwrap_or("").trim().to_owned();
        let merge = lines.next().unwrap_or("").split_whitespace().count() > 1;
        let name = lines.next().unwrap_or("").trim();
        let email = lines.next().unwrap_or("").trim();
        let mut commit = CommitText {
            sha,
            writers: Vec::new(),
            hand_edits: Vec::new(),
            fallback: Vec::new(),
            author: format!("{name} {email}"),
            merge,
        };
        for line in lines.next().unwrap_or("").lines() {
            let Some((key, val)) = line.trim().split_once(':') else {
                continue;
            };
            let val = val.trim().to_owned();
            match key.trim().to_ascii_lowercase().as_str() {
                "writer" => commit.writers.push(val),
                "hand-edit" => commit.hand_edits.push(val),
                "author" | "co-authored-by" | "signed-off-by" => commit.fallback.push(val),
                _ => {}
            }
        }
        commits.push(commit);
    }

    let texts: BTreeSet<String> = commits
        .iter()
        .flat_map(|c| {
            c.writers
                .iter()
                .chain(&c.hand_edits)
                .chain(&c.fallback)
                .chain(std::iter::once(&c.author))
        })
        .cloned()
        .collect();
    let texts: BTreeSet<String> = texts
        .into_iter()
        .chain(leg_models.iter().map(|m| (*m).to_owned()))
        .collect();
    let table = resolve_families(&texts, python)?;
    let family_of = |text: &str| table.get(text).cloned().flatten();

    let has_ordinary = commits.iter().any(|c| !c.merge);
    let mut models = BTreeSet::new();
    for model in leg_models {
        match family_of(model) {
            Some(f) => {
                models.insert(f);
            }
            None => return Err(format!("refused: unknown writer family of model {model}")),
        }
    }
    let mut per_commit = Vec::new();
    for c in &commits {
        let mut families = BTreeSet::new();
        let mut explicit = !c.writers.is_empty();
        for w in &c.writers {
            match family_of(w) {
                Some(f) => {
                    families.insert(f);
                }
                None => {
                    return Err(format!(
                        "refused: unknown writer family in Writer trailer on {}: {w}",
                        short(&c.sha)
                    ));
                }
            }
        }
        let mut fallback = c.fallback.clone();
        for h in &c.hand_edits {
            if let Some(f) = family_of(h) {
                explicit = true;
                families.insert(f);
            } else if !is_non_family_hand_edit(h) && h != "none" {
                fallback.push(h.clone());
            }
        }
        // A merge's author is only evidence when the range holds nothing but merges.
        if !(explicit || (c.merge && has_ordinary)) {
            let found: Vec<String> = fallback.iter().filter_map(|t| family_of(t)).collect();
            if found.is_empty() {
                families.extend(family_of(&c.author));
            } else {
                families.extend(found);
            }
        }
        per_commit.push((c.sha.clone(), families));
    }
    Ok(RangeFamilies { per_commit, models })
}

#[cfg(test)]
#[path = "writer_families_tests.rs"]
mod tests;

#[cfg(test)]
use crate::test_python;

#[cfg(test)]
#[test]
fn family_table_uses_the_checkout_without_inherited_python_settings() {
    let texts = BTreeSet::from(["gpt-6.2-sol".to_owned()]);
    let families = resolve_families(&texts, &test_python::command).unwrap();
    assert_eq!(families["gpt-6.2-sol"].as_deref(), Some("openai"));
}
