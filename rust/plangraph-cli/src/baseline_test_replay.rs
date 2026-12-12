//! Pinned, same-scope replay of an observed Cargo test failure.
use crate::land::git::{out, Checkout};
use pg_worker_core::run::record_io::{atomic_write_private, ensure_private_dir};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

#[path = "baseline_test_result.rs"]
mod result;
use result::{classify, inside_checkout, local_path, parse, values, Observation};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const TEMPORAL: &[&str] = &[
    "cargo",
    "run",
    "--manifest-path",
    "rust/Cargo.toml",
    "-p",
    "pg-spawnd",
    "--bin",
    "ci-temporal",
    "--",
];
const ENV: &[&str] = &[
    "PATH",
    "HOME",
    "USERPROFILE",
    "SystemRoot",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "RUSTUP_TOOLCHAIN",
    "CARGO_INCREMENTAL",
    "CARGO_BUILD_JOBS",
    "CARGO_BUILD_RUSTFLAGS",
    "CARGO_BUILD_TARGET",
    "RUSTFLAGS",
    "CARGO_ENCODED_RUSTFLAGS",
    "RUSTC",
    "RUSTDOC",
    "RUSTC_WRAPPER",
    "RUSTC_WORKSPACE_WRAPPER",
    "RUST_TEST_THREADS",
    "RUST_TEST_NOCAPTURE",
    "RUST_BACKTRACE",
    "PYTEST_TEST_TIMEOUT",
    "RUNNER_TEMP",
    "TEMPORAL_CLI",
];

#[derive(Serialize, Deserialize)]
struct Receipt {
    schema: u8,
    base_sha: String,
    candidate_sha: String,
    cwd: PathBuf,
    argv: Vec<String>,
    context: Context,
    original: Observation,
}

#[derive(Serialize, Deserialize)]
struct Context {
    runner: String,
    toolchain: String,
    os: String,
    arch: String,
    profile: String,
    triple: String,
    execution_mode: String,
    target_role: String,
    env: BTreeMap<String, String>,
}

/// Dispatch the pinned test subcommands, leaving the other baseline commands to telemetry.
pub(super) fn run(effective: &BTreeMap<String, String>, args: &[String]) -> Result<i32> {
    let cwd = std::env::current_dir()?;
    let root = PathBuf::from(out(&cwd, &["rev-parse", "--show-toplevel"])?).canonicalize()?;
    match args {
        [cmd, base_flag, base, out_flag, dest, separator, argv @ ..]
            if cmd == "capture-test" && base_flag == "--base" && out_flag == "--out" && separator == "--" =>
        {
            let cwd = cwd.canonicalize()?.strip_prefix(&root)?.to_path_buf();
            capture(&root, &cwd, effective, base, Path::new(dest), argv)
        }
        [cmd, receipt_flag, receipt, out_flag, dest]
            if cmd == "replay-test" && receipt_flag == "--receipt" && out_flag == "--out" =>
        {
            replay(&root, effective, Path::new(receipt), Path::new(dest))
        }
        _ => Err("usage: baseline capture-test --base REV --out DIR -- cargo test … | baseline replay-test --receipt FILE --out DIR".into()),
    }
}

/// Resolve a commit object even when the argument resembles a Git option.
fn pin(root: &Path, revision: &str) -> Result<String> {
    Ok(out(
        root,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{revision}^{{commit}}"),
        ],
    )?)
}

/// Accept direct Cargo test and the affected runner's exact ci-temporal wrapper.
fn test_argv(argv: &[String]) -> Result<&[String]> {
    let cargo = if argv.iter().take(TEMPORAL.len()).eq(TEMPORAL) {
        &argv[TEMPORAL.len()..]
    } else {
        argv
    };
    match cargo {
        [program, verb, ..] if program == "cargo" && verb == "test" => {
            if values(cargo, "--target-dir").next().is_some()
                || values(cargo, "--manifest-path").any(|path| !local_path(Path::new(path)))
            {
                return Err(
                    "unsupported_runner: use a checkout-relative manifest and managed target"
                        .into(),
                );
            }
            Ok(cargo)
        }
        _ => Err("unsupported_runner".into()),
    }
}

/// Relocate checkout-relative values and reconstruct exactly the allowed command environment.
fn child(program: &str, root: &Path, cwd: &Path, env: &BTreeMap<String, String>) -> Command {
    let mut command = Command::new(program);
    command.current_dir(root.join(cwd)).env_clear().envs(
        env.iter()
            .map(|(key, value)| (key, value.replace("<checkout>", &root.to_string_lossy()))),
    );
    command.env("CARGO_TERM_COLOR", "never");
    command
}

/// Probe the tool the same way the suite would resolve it.
fn version(
    program: &str,
    flag: &str,
    root: &Path,
    cwd: &Path,
    env: &BTreeMap<String, String>,
) -> Result<String> {
    let output = child(program, root, cwd, env).arg(flag).output()?;
    if !output.status.success() || output.stdout.is_empty() {
        return Err(format!("context_mismatch: {program} version unavailable").into());
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

/// Use the admitted build placement when provided, and an independent target for each execution.
fn placement(effective: &BTreeMap<String, String>) -> Option<&Path> {
    effective
        .get("CARGO_TARGET_DIR")
        .filter(|path| !path.is_empty())
        .map(Path::new)
}

/// Describe the effective compiler suite, with command and environment controls recorded separately.
fn context(
    root: &Path,
    cwd: &Path,
    effective: &BTreeMap<String, String>,
    argv: &[String],
) -> Result<Context> {
    let cargo = test_argv(argv)?;
    let env: BTreeMap<_, _> = ENV
        .iter()
        .filter_map(|&key| {
            let value = effective.get(key)?.replace(root.to_str()?, "<checkout>");
            Some((key.to_owned(), value))
        })
        .collect();
    let runner = version("cargo", "-Vv", root, cwd, &env)?;
    let rustc = env.get("RUSTC").map_or("rustc", String::as_str);
    let toolchain = version(
        &rustc.replace("<checkout>", &root.to_string_lossy()),
        "-vV",
        root,
        cwd,
        &env,
    )?;
    let triple = values(cargo, "--target")
        .last()
        .or_else(|| env.get("CARGO_BUILD_TARGET").map(String::as_str))
        .or_else(|| {
            toolchain
                .lines()
                .find_map(|line| line.strip_prefix("host: "))
        })
        .ok_or("context_mismatch: compiler target unavailable")?
        .to_owned();
    let profile = values(cargo, "--profile").last().unwrap_or_else(|| {
        if cargo
            .iter()
            .take_while(|arg| *arg != "--")
            .any(|arg| arg == "--release")
        {
            "release"
        } else {
            "test"
        }
    });
    Ok(Context {
        runner,
        toolchain,
        os: std::env::consts::OS.into(),
        arch: std::env::consts::ARCH.into(),
        profile: profile.to_owned(),
        triple,
        execution_mode: if argv.len() == cargo.len() {
            "cargo"
        } else {
            "ci-temporal"
        }
        .into(),
        target_role: if placement(effective).is_some() {
            "admitted"
        } else {
            "temporary"
        }
        .into(),
        env,
    })
}

/// Reserve a fresh attempt destination so a replay cannot overwrite its source receipt.
fn attempt(path: &Path) -> Result<()> {
    ensure_private_dir(path)?;
    if fs::read_dir(path)?.next().is_some() {
        return Err("attempt directory must be empty".into());
    }
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path.join(".attempt"))?;
    Ok(())
}

/// Bind a clean source and its comparison revision before running the original selector.
fn capture(
    root: &Path,
    cwd: &Path,
    effective: &BTreeMap<String, String>,
    base: &str,
    dest: &Path,
    argv: &[String],
) -> Result<i32> {
    test_argv(argv)?;
    if !out(root, &["status", "--porcelain", "--untracked-files=all"])?.is_empty() {
        return Err("dirty_checkout".into());
    }
    let base_sha = pin(root, base).map_err(|error| format!("unresolved_base: {error}"))?;
    let candidate_sha = pin(root, "HEAD")?;
    let context = context(root, cwd, effective, argv)?;
    attempt(dest)?;
    let mut receipt = Receipt {
        schema: 1,
        base_sha,
        candidate_sha: candidate_sha.clone(),
        cwd: if cwd.as_os_str().is_empty() {
            ".".into()
        } else {
            cwd.to_owned()
        },
        argv: argv.into(),
        context,
        original: Observation::new(&candidate_sha, "infrastructure_failed"),
    };
    receipt.original = observe(root, effective, &receipt, &candidate_sha, dest, "original")?;
    atomic_write_private(
        &dest.join("receipt.json"),
        &serde_json::to_vec_pretty(&receipt)?,
    )?;
    Ok(receipt.original.exit_code.unwrap_or(1))
}

/// Validate full pins and local paths before replaying the exact recorded invocation.
fn replay(
    root: &Path,
    effective: &BTreeMap<String, String>,
    source: &Path,
    dest: &Path,
) -> Result<i32> {
    let receipt: Receipt = serde_json::from_slice(&fs::read(source)?)?;
    if receipt.schema != 1
        || receipt.original.head_sha != receipt.candidate_sha
        || receipt.original.outcome != "failed"
        || receipt.original.failed_test.is_none()
        || receipt.original.exit_code != Some(101)
        || receipt.original.test_count.unwrap_or_default() == 0
        || !local_path(&receipt.cwd)
        || receipt
            .context
            .env
            .keys()
            .any(|key| !ENV.contains(&key.as_str()))
    {
        return Err("incomplete test receipt".into());
    }
    test_argv(&receipt.argv)?;
    for sha in [&receipt.base_sha, &receipt.candidate_sha] {
        if pin(root, sha)? != *sha {
            return Err("receipt must name full commits".into());
        }
    }
    attempt(dest)?;
    let candidate = observe(
        root,
        effective,
        &receipt,
        &receipt.candidate_sha,
        dest,
        "candidate",
    )?;
    let base = observe(root, effective, &receipt, &receipt.base_sha, dest, "base")?;
    let (classification, reason) = classify(&receipt.original, &candidate, &base);
    let result = serde_json::json!({"schema": 1, "base_sha": receipt.base_sha, "candidate_sha": receipt.candidate_sha,
        "argv": receipt.argv, "cwd": receipt.cwd, "context": receipt.context,
        "classification": classification, "reason": reason, "base": base, "candidate": candidate});
    atomic_write_private(
        &dest.join("comparison.json"),
        &serde_json::to_vec_pretty(&result)?,
    )?;
    Ok(0)
}

/// Confirm the recorded runner and compiler before invoking the suite at a detached revision.
fn observe(
    root: &Path,
    effective: &BTreeMap<String, String>,
    receipt: &Receipt,
    sha: &str,
    dest: &Path,
    label: &str,
) -> Result<Observation> {
    let checkout = Checkout::new(root, sha)?;
    let path = checkout.path();
    let inside = inside_checkout(path, &receipt.cwd, test_argv(&receipt.argv)?);
    let Context {
        runner,
        toolchain,
        os,
        arch,
        target_role,
        env,
        ..
    } = &receipt.context;
    let rustc = env
        .get("RUSTC")
        .map_or("rustc", String::as_str)
        .replace("<checkout>", &path.to_string_lossy());
    let placed = placement(effective);
    let comparable = inside
        && os == std::env::consts::OS
        && arch == std::env::consts::ARCH
        && (placed.is_some() && target_role == "admitted"
            || placed.is_none() && target_role == "temporary")
        && version("cargo", "-Vv", path, &receipt.cwd, env)
            .as_ref()
            .is_ok_and(|v| v == runner)
        && version(&rustc, "-vV", path, &receipt.cwd, env)
            .as_ref()
            .is_ok_and(|v| v == toolchain);
    let mut result = Observation::new(sha, "context_mismatch");
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    if comparable {
        let target = match placed {
            Some(target) => tempfile::tempdir_in(target),
            None => tempfile::tempdir(),
        }?;
        match child("cargo", path, &receipt.cwd, env)
            .args(&receipt.argv[1..])
            .env("CARGO_TARGET_DIR", target.path())
            .output()
        {
            Ok(output) => {
                result = parse(sha, path, &receipt.cwd, test_argv(&receipt.argv)?, &output);
                stdout = output.stdout;
                stderr = output.stderr;
            }
            Err(error) => {
                result.outcome = "infrastructure_failed".into();
                stderr = error.to_string().into_bytes();
            }
        }
    }
    atomic_write_private(&dest.join(format!("{label}.stdout")), &stdout)?;
    atomic_write_private(&dest.join(format!("{label}.stderr")), &stderr)?;
    Ok(result)
}
