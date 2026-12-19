//! Shared seconds-fast validation of an exact, completed writer head.
use pg_worker_core::fast_check_stamp::Check;
use serde_json::{json, Value};
use std::{
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};

#[path = "head_gate_policy.rs"]
mod policy_binary;
#[path = "head_gate_remote.rs"]
mod remote;
use remote::remote_head;

/// The inputs pinned by the writer's run record.
pub struct Gate<'a> {
    pub cwd: &'a Path,
    pub base: &'a str,
    pub head: &'a str,
    pub keys: &'a [String],
    pub words: Option<&'a Path>,
}

pub type Checks = (String, Vec<Check>);
pub type Lease = Option<Box<dyn std::any::Any>>;

#[cfg(test)]
#[test]
fn batch_fix_head_gate_refuses_removed_tracked_script() {
    let directory = tempfile::tempdir().unwrap();
    let cwd = directory.path();
    let fixture_git = |args: &[&str]| {
        assert!(pg_worker_core::git_test_support::command(cwd)
            .args(args)
            .status()
            .unwrap()
            .success());
    };
    fixture_git(&["init", "-q"]);
    std::fs::create_dir(cwd.join("tools")).unwrap();
    let script = cwd.join("tools/check_file_size.py");
    std::fs::write(&script, "").unwrap();
    fixture_git(&["add", "."]);
    fixture_git(&["commit", "-qm", "base"]);
    let base = git(cwd, &["rev-parse", "HEAD"]).unwrap();
    for delete in [false, true] {
        std::fs::remove_file(&script).unwrap();
        if delete {
            fixture_git(&["commit", "-qam", "remove gate"]);
        }
        let head = git(cwd, &["rev-parse", "HEAD"]).unwrap();
        let result = run(&Gate {
            cwd,
            base: &base,
            head: &head,
            keys: &[],
            words: None,
        });
        assert!(result.unwrap_err().contains("check_file_size.py"));
        if !delete {
            std::fs::write(&script, "").unwrap();
        }
    }
}

/// Return the configured private vocabulary on hosts that have one.
pub fn scrub_words() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(|home| Path::new(&home).join(".config/plangraph/scrub-words.txt"))
        .filter(|path| path.is_file())
}

/// Construct a git process independent of the launcher's current directory or Git environment.
pub fn git(cwd: &Path, args: &[&str]) -> Result<String, String> {
    let out = pg_worker_core::workspace_resolver::git_command(cwd)
        .args(args)
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// Validate the head with the local launch environment.
pub fn run(gate: &Gate<'_>) -> Result<Checks, String> {
    run_with(
        gate,
        |program| Command::new(program),
        |command| policy_lease(gate, command),
    )
}

/// Keep the shared policy build target leased for the lifetime of the policy subprocess.
fn policy_lease(gate: &Gate<'_>, command: &mut Command) -> Result<Lease, String> {
    #[cfg(target_os = "linux")]
    if gate.cwd.join("rust/pg-policy/Cargo.toml").is_file() {
        use pg_worker_core::{cargo_build_target, cargo_cache};
        let build = cargo_build_target::resolve(None).map_err(|e| e.to_string())?;
        command
            .env("CARGO_TARGET_DIR", &build.primary)
            .env("CARGO_BUILD_BUILD_DIR", &build.primary);
        return cargo_cache::build_writer_lease(&build, &build.primary)
            .map(|lease| Some(Box::new(lease) as Box<dyn std::any::Any>))
            .map_err(|e| e.to_string());
    }
    let _ = (gate, command);
    Ok(None)
}

/// Validate the same gate set using the native writer's pinned command environment and lease.
pub fn run_with(
    gate: &Gate<'_>,
    command: impl Fn(&str) -> Command,
    prepare_policy: impl Fn(&mut Command) -> Result<Lease, String>,
) -> Result<Checks, String> {
    run_for_push_with(gate, None, command, prepare_policy)
}

/// Scope the commit checks to an admitted push branch's advertised tip.
pub fn run_for_push_with(
    gate: &Gate<'_>,
    target: Option<&str>,
    command: impl Fn(&str) -> Command,
    prepare_policy: impl Fn(&mut Command) -> Result<Lease, String>,
) -> Result<Checks, String> {
    run_with_commit_floor(gate, target, None, command, prepare_policy)
}

/// Keep the full package diff for file gates and use a verified ancestry floor for commit gates.
pub fn run_with_commit_floor(
    gate: &Gate<'_>,
    target: Option<&str>,
    commit_floor: Option<&str>,
    command: impl Fn(&str) -> Command,
    prepare_policy: impl Fn(&mut Command) -> Result<Lease, String>,
) -> Result<Checks, String> {
    if gate.base.starts_with('-') {
        return Err("base must be a commit or ref".into());
    }
    git(
        gate.cwd,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{}^{{commit}}", gate.base),
        ],
    )?;
    if git(gate.cwd, &["rev-parse", "HEAD"])? != gate.head {
        return Err(format!("worktree is not at {}", gate.head));
    }
    let commit_base = match target {
        Some(target) => remote_head(gate.cwd, target, &command)?,
        None => None,
    };
    let commit_base = commit_base.as_deref().or(commit_floor).unwrap_or(gate.base);
    check_item_trailers(gate, commit_base)?;
    let range = |base, extra: &[&str]| -> Vec<String> {
        extra
            .iter()
            .copied()
            .chain(["--base", base, "--head", gate.head])
            .map(str::to_owned)
            .collect()
    };
    let diff_range = format!("{}...{}", gate.base, gate.head);
    let diff = command("git")
        .current_dir(gate.cwd)
        .args(["diff", "--check", &diff_range, "--"])
        .output()
        .map_err(|e| e.to_string())?;
    if !diff.status.success() {
        let stdout = String::from_utf8_lossy(&diff.stdout);
        let diagnostics = stdout
            .lines()
            .filter(|line| !line.starts_with('+'))
            .collect::<Vec<_>>()
            .join("\n");
        return Err(format!(
            "diff-check: {diagnostics}{}",
            String::from_utf8_lossy(&diff.stderr)
        ));
    }
    let mut gates = vec![
        ("check_file_size.py", vec![]),
        ("check_changelog_docs.py", range(gate.base, &[])),
        ("ci_commit_gate.py", range(commit_base, &["check"])),
    ];
    if let Some(words) = gate.words {
        let mut args = range(gate.base, &[]);
        args.extend(["--words".into(), words.to_string_lossy().into_owned()]);
        gates.push(("preflight_private_scrub.py", args));
    }
    gates.push(("check_new_code_lang.py", vec![]));
    let gate_paths: Vec<_> = gates
        .iter()
        .map(|(name, _)| format!("tools/{name}"))
        .collect();
    let tracked = |revision: &str| {
        let mut args = vec!["ls-tree", "-r", "--name-only", revision, "--"];
        args.extend(gate_paths.iter().map(String::as_str));
        git(gate.cwd, &args)
    };
    let base_gates = tracked(gate.base)?;
    let head_gates = tracked(gate.head)?;
    let mut log = String::new();
    let mut ran = Vec::new();
    let mut staged_policy = None;
    let mut policy_lease = None;
    let mut policy_env = Vec::new();
    for ((name, args), relative) in gates.into_iter().zip(gate_paths) {
        let path = gate.cwd.join(&relative);
        let at_head = head_gates.lines().any(|gate| gate == relative);
        // Foreign repositories may supply none of these gates. Once a gate is
        // tracked, its absence on the checked head or in a sparse checkout is a refusal.
        if (at_head && !path.is_file())
            || (!at_head && base_gates.lines().any(|gate| gate == relative))
        {
            return Err(format!("{relative}: required gate script is missing"));
        }
        if !path.is_file() {
            continue;
        }
        let language = name == "check_new_code_lang.py";
        let docs = name == "check_changelog_docs.py";
        if language
            && gate.cwd.join("rust/Cargo.toml").is_file()
            && !git(
                gate.cwd,
                &["diff", "--name-only", &diff_range, "--", "*.rs"],
            )?
            .is_empty()
        {
            let fmt = command("cargo")
                .current_dir(gate.cwd.join("rust"))
                .args(["fmt", "--check"])
                .output()
                .map_err(|e| e.to_string())?;
            if !fmt.status.success() {
                return Err(format!(
                    "cargo fmt --check: {}{}",
                    String::from_utf8_lossy(&fmt.stdout),
                    String::from_utf8_lossy(&fmt.stderr)
                ));
            }
        }
        let mut child = command(if cfg!(windows) { "python" } else { "python3" });
        child.arg(path).args(args).current_dir(gate.cwd);
        if docs || language {
            child
                .env("CLASS_SEARCH_BASE", commit_base)
                .env("NEWCODE_BASE", gate.base);
        }
        let started = std::time::Instant::now();
        if (language || docs)
            && staged_policy.is_none()
            && gate.cwd.join(policy_binary::MANIFEST).is_file()
        {
            policy_lease = prepare_policy(&mut child)?;
            policy_env = child
                .get_envs()
                .map(|(name, value)| (name.to_owned(), value.map(std::ffi::OsStr::to_owned)))
                .collect();
            let mut cargo = command("cargo");
            for (key, value) in child.get_envs() {
                match value {
                    Some(value) => cargo.env(key, value),
                    None => cargo.env_remove(key),
                };
            }
            staged_policy = Some(
                policy_binary::build(&mut cargo, gate.cwd).map_err(|e| format!("{name}: {e}"))?,
            );
        }
        if let Some(policy) = staged_policy.as_ref().filter(|_| language || docs) {
            for (key, value) in &policy_env {
                match value {
                    Some(value) => child.env(key, value),
                    None => child.env_remove(key),
                };
            }
            child.env("PG_POLICY_BIN", policy.as_os_str());
        }
        let output = child.output().map_err(|e| format!("{name}: {e}"))?;
        if language {
            drop(policy_lease.take());
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !output.status.success() {
            return Err(format!(
                "{name}: command failed ({}):\nstdout: {}\nstderr: {}",
                output.status,
                stdout.trim(),
                stderr.trim()
            ));
        }
        log.push_str(&format!(
            "== {name} ({})\n{stdout}{stderr}\n",
            output.status
        ));
        ran.push(Check {
            label: name.trim_end_matches(".py").replace('_', "-"),
            rc: 0,
            seconds: started.elapsed().as_secs_f64(),
        });
    }
    if git(gate.cwd, &["rev-parse", "HEAD"])? != gate.head {
        return Err("HEAD changed during head gate".into());
    }
    Ok((log, ran))
}

/// Bind all writer-owned commits to admitted keys, excluding upstream refresh imports.
fn check_item_trailers(gate: &Gate<'_>, base: &str) -> Result<(), String> {
    let range = format!("{base}..{}", gate.head);
    let upstream = git(
        gate.cwd,
        &["rev-parse", "--verify", "refs/remotes/origin/main"],
    )
    .ok()
    .map(|sha| format!("^{sha}"));
    let mut args = vec![
        "log",
        "-z",
        "--format=%H%x00%(trailers:key=Plan-Item,valueonly,unfold)",
        &range,
    ];
    args.extend(upstream.as_deref());
    args.push("--");
    // Preserve NUL framing even when a commit has an empty trailer list.
    let log = git(gate.cwd, &args)?;
    let mut records = log.split_terminator('\0');
    while let (Some(commit), Some(trailers)) = (records.next(), records.next()) {
        if !gate.keys.is_empty() && trailers.trim().is_empty() {
            return Err(format!("commit {commit}: missing Plan-Item trailer"));
        }
        for item in trailers
            .lines()
            .map(str::trim)
            .filter(|item| !item.is_empty())
        {
            if !gate.keys.iter().any(|key| key == item) {
                return Err(format!("commit {commit}: Plan-Item outside writer brief: {item}. Use typed steer with add_items or correct the trailer in your unpushed commit."));
            }
        }
    }
    Ok(())
}

/// Encode a result so both lifecycle publishers use the same diagnostic fields.
pub fn diagnostic(base: &str, head: &str, ok: bool, output: &str) -> Value {
    json!({"gate":"head-gate", "base":base, "head":head, "ok":ok, "diagnostic":output})
}

/// Check a local head from a brief file and optionally write the diagnostic to disk.
pub fn execute(args: &[String], out: &mut dyn Write) -> Result<i32, String> {
    let usage = "head-gate --worktree DIR --base REV --head SHA --brief FILE [--words FILE] [--record FILE]";
    let mut options = std::collections::BTreeMap::new();
    let (pairs, remainder) = args.as_chunks::<2>();
    for pair in pairs {
        let flag = pair[0].as_str();
        if !matches!(
            flag,
            "--worktree" | "--base" | "--head" | "--brief" | "--words" | "--record"
        ) || options.insert(flag, pair[1].as_str()).is_some()
        {
            return Err(usage.into());
        }
    }
    if !remainder.is_empty() {
        return Err(usage.into());
    }
    let required = |name| options.get(name).copied().ok_or_else(|| usage.to_owned());
    let cwd = Path::new(required("--worktree")?)
        .canonicalize()
        .map_err(|e| e.to_string())?;
    let base = required("--base")?;
    let head = required("--head")?;
    let brief = std::fs::read_to_string(required("--brief")?).map_err(|e| e.to_string())?;
    let keys = crate::batch_writer_brief::typed_keys(&brief)
        .unwrap_or_else(|| Ok(crate::lane_guard::item_keys(&brief)))?;
    let words = options
        .get("--words")
        .map(PathBuf::from)
        .or_else(scrub_words);
    let result = run(&Gate {
        cwd: &cwd,
        base,
        head,
        keys: &keys,
        words: words.as_deref(),
    });
    let message = match &result {
        Ok((log, _)) => log,
        Err(error) => error,
    };
    let value = diagnostic(base, head, result.is_ok(), message);
    if let Some(record) = options.get("--record") {
        pg_worker_core::run::record_io::atomic_write_private(
            Path::new(record),
            value.to_string().as_bytes(),
        )
        .map_err(|e| e.to_string())?;
    }
    writeln!(out, "{value}").map_err(|e| e.to_string())?;
    Ok(i32::from(result.is_err()))
}

#[cfg(test)]
#[path = "head_gate_tests.rs"]
mod tests;
