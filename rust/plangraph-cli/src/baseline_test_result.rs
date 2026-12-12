//! Interpret Cargo and libtest output for pinned baseline comparisons.
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Component, Path},
    process::Output,
};

/// Read an option in its separate or equals form, before the libtest arguments.
pub(super) fn values<'a>(args: &'a [String], name: &'a str) -> impl Iterator<Item = &'a str> {
    args.iter()
        .take_while(|arg| *arg != "--")
        .enumerate()
        .filter_map(move |(i, arg)| {
            if arg == name {
                return args.get(i + 1).map(String::as_str);
            }
            arg.strip_prefix(name)?.strip_prefix('=')
        })
}

/// The replay resolves recorded paths relative to each detached revision.
pub(super) fn local_path(path: &Path) -> bool {
    path.components()
        .all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
}

/// Refuse checkout paths that resolve through a symlink outside the pinned checkout.
pub(super) fn inside_checkout(root: &Path, cwd: &Path, argv: &[String]) -> bool {
    let Ok(root) = root.canonicalize() else {
        return false;
    };
    let Ok(cwd) = root.join(cwd).canonicalize() else {
        return false;
    };
    cwd.starts_with(&root)
        && values(argv, "--manifest-path").all(|path| match cwd.join(path).canonicalize() {
            Ok(manifest) => manifest.starts_with(&root),
            Err(error) => error.kind() == std::io::ErrorKind::NotFound,
        })
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct FailedTest {
    package: String,
    binary: String,
    test: String,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Observation {
    pub(super) head_sha: String,
    pub(super) outcome: String,
    pub(super) exit_code: Option<i32>,
    pub(super) test_count: Option<u64>,
    pub(super) failed_test: Option<FailedTest>,
}

impl Observation {
    /// Initialize an observation that grants no classification until a suite result is parsed.
    pub(super) fn new(sha: &str, outcome: &str) -> Self {
        Self {
            head_sha: sha.into(),
            outcome: outcome.into(),
            exit_code: None,
            test_count: None,
            failed_test: None,
        }
    }
}

/// Refuse definitive attribution until the original failing test repeats on the candidate.
pub(super) fn classify<'a>(
    original: &Observation,
    candidate: &'a Observation,
    base: &'a Observation,
) -> (&'static str, Option<&'a str>) {
    let reason = match candidate.outcome.as_str() {
        "failed" if candidate.failed_test == original.failed_test => match base.outcome.as_str() {
            "passed" => return ("candidate_only", None),
            "failed" if base.failed_test == original.failed_test => return ("inherited", None),
            "failed" => "base_failed_differently",
            other => other,
        },
        "passed" | "failed" => "candidate_did_not_repeat",
        other => other,
    };
    ("inconclusive", Some(reason))
}

/// Parse completed libtest target summaries and bind a single failure to Cargo's target identity.
pub(super) fn parse(
    sha: &str,
    root: &Path,
    cwd: &Path,
    argv: &[String],
    output: &Output,
) -> Observation {
    let mut result = Observation::new(sha, "infrastructure_failed");
    result.exit_code = output.status.code();
    let stderr = String::from_utf8_lossy(&output.stderr);
    if stderr.contains("no test target named")
        || stderr.contains("did not match any packages")
        || stderr.contains("no library targets found")
        || stderr.contains("no bin target named")
    {
        result.outcome = "missing_target".into();
        return result;
    }
    if stderr.contains("error: could not compile") || stderr.contains("error[E") {
        result.outcome = "compile_failed".into();
        return result;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut suites = Vec::new();
    let mut failed_name = None;
    for line in stdout.lines() {
        if let Some(test) = line
            .strip_prefix("test ")
            .and_then(|line| line.strip_suffix(" ... FAILED"))
        {
            failed_name = Some(test);
        }
        if let Some(summary) = line.strip_prefix("test result: ") {
            let Some((verdict, numbers)) = summary.split_once(". ") else {
                return result;
            };
            let counts: Vec<u64> = numbers
                .split(';')
                .take(4)
                .filter_map(|field| field.split_whitespace().next()?.parse().ok())
                .collect();
            if counts.len() != 4 || verdict != if counts[1] == 0 { "ok" } else { "FAILED" } {
                return result;
            }
            let Some(executed) = counts[0]
                .checked_add(counts[1])
                .and_then(|n| n.checked_add(counts[3]))
            else {
                return result;
            };
            suites.push((executed, counts[1], failed_name.take()));
        }
    }
    let total = suites.iter().map(|suite| suite.0).sum();
    if suites.is_empty() {
        return result;
    }
    result.test_count = Some(total);
    let failures: u64 = suites.iter().map(|suite| suite.1).sum();
    if output.status.success() && failures == 0 {
        result.outcome = if total == 0 { "zero_tests" } else { "passed" }.into();
    } else if output.status.code() == Some(101) && failures == 1 {
        let targets: Vec<_> = stderr
            .lines()
            .filter_map(|line| line.trim().strip_prefix("Running "))
            .collect();
        if targets.len() == suites.len() {
            for (target, (_, failed, name)) in targets.into_iter().zip(&suites) {
                if let (1, Some(name)) = (failed, name) {
                    result.failed_test = failure_identity(root, cwd, argv, target, name);
                }
            }
        }
        if result.failed_test.is_some() {
            result.outcome = "failed".into();
        }
    }
    result
}

/// Identify the package from a unique selector or the source's owning Cargo manifest.
fn failure_identity(
    root: &Path,
    cwd: &Path,
    argv: &[String],
    target: &str,
    name: &str,
) -> Option<FailedTest> {
    let (source, binary) = target.trim_end_matches(')').rsplit_once(" (")?;
    let binary = Path::new(binary).file_stem()?.to_str()?;
    let binary = binary
        .rsplit_once('-')
        .filter(|(_, hash)| hash.bytes().all(|c| c.is_ascii_hexdigit()))
        .map_or(binary, |(name, _)| name);
    let selected: Vec<_> = values(argv, "-p")
        .chain(values(argv, "--package"))
        .collect();
    let package = if let [package] = selected.as_slice() {
        package.split('@').next()?.to_owned()
    } else {
        let cwd = root.join(cwd);
        let anchor = values(argv, "--manifest-path")
            .last()
            .and_then(|manifest| cwd.join(manifest).parent().map(Path::to_owned))
            .unwrap_or(cwd);
        let source = anchor.join(source.strip_prefix("unittests ").unwrap_or(source));
        source
            .parent()?
            .ancestors()
            .take_while(|dir| dir.starts_with(root))
            .find_map(|dir| {
                let manifest = fs::read_to_string(dir.join("Cargo.toml"))
                    .ok()?
                    .parse::<toml::Value>()
                    .ok()?;
                Some(manifest.get("package")?.get("name")?.as_str()?.to_owned())
            })?
    };
    Some(FailedTest {
        package,
        binary: binary.to_owned(),
        test: name.to_owned(),
    })
}
