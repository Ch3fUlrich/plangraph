//! Check merged parents against the writer launch and current open PRs.
mod ancestry;
mod parts;
mod snapshot;

use pg_worker_core::host_command::capture_until;
use serde::Deserialize;
use std::{
    collections::BTreeSet,
    io,
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pull {
    number: u64,
    head_ref_name: String,
    head_ref_oid: String,
    is_cross_repository: bool,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    body: Option<String>,
}

/// Verify a full lowercase SHA-1 as supplied by GitHub.
fn valid_oid(oid: &str) -> bool {
    oid.len() == 40 && valid_git_oid(oid)
}

/// Local Git pushes can use SHA-256 even though GitHub supplies SHA-1 pull heads.
fn valid_git_oid(oid: &str) -> bool {
    matches!(oid.len(), 40 | 64)
        && oid
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Use the same Git object view as the rest of the hook.
fn git(args: &[&str]) -> io::Result<Output> {
    require_success(ancestry::Git(None).run(args)?)
}

/// Run the open-PR check after the hook has checked whitespace and trailers.
pub fn run(args: &[String]) -> i32 {
    run_with_prior_ci(args, |_, _| Ok(()))
}

/// Check earlier CI evidence for the exact head of an existing same-repository PR.
pub fn run_with_prior_ci(
    args: &[String],
    prior_ci: impl Fn(&str, &str) -> Result<(), String>,
) -> i32 {
    let args = match args {
        [mode, rest @ ..] if mode == "--snapshot" => return snapshot::run(rest),
        // Older hook checkouts pass the interpreter and gate path to the same entry point.
        [remote, oid, _, _, base, head] => return run_push(remote, oid, base, head, &prior_ci),
        args => args,
    };
    let [remote_ref, remote_oid, base, head] = args else {
        eprintln!("usage: plangraph pre-push-open-pr REMOTE_REF REMOTE_OID MAIN HEAD");
        return 2;
    };
    run_push(remote_ref, remote_oid, base, head, &prior_ci)
}

/// Check one destination after whitespace and trailers have passed.
fn run_push(
    remote_ref: &str,
    remote_oid: &str,
    base: &str,
    head: &str,
    prior_ci: &dyn Fn(&str, &str) -> Result<(), String>,
) -> i32 {
    if remote_ref == "refs/heads/alpha" {
        return 0;
    }
    match check(remote_ref, remote_oid, base, head, prior_ci) {
        Ok(code) => code,
        Err(reason) => {
            eprintln!("pre-push: {reason}: push refused");
            1
        }
    }
}

/// Use the launch SHA supplied by the writer driver, never a moving integration or remote writer ref.
fn check(
    remote_ref: &str,
    remote_oid: &str,
    base: &str,
    head: &str,
    prior_ci: &dyn Fn(&str, &str) -> Result<(), String>,
) -> Result<i32, String> {
    if base.len() != head.len() || !valid_git_oid(base) || !valid_git_oid(head) {
        return Err("invalid open PR check range".into());
    }
    let branch = remote_ref.strip_prefix("refs/heads/").unwrap_or_default();
    let launch = std::env::var_os("PLANGRAPH_WRITER_LAUNCH_BASE");
    let launch = launch
        .as_deref()
        .map(|sha| {
            sha.to_str()
                .filter(|sha| sha.len() == head.len() && valid_git_oid(sha))
                .ok_or("invalid writer launch base")
        })
        .transpose()?;
    let writer = launch.is_some()
        || branch.starts_with("lane/")
        || branch
            .split_once('/')
            .is_some_and(|(_, name)| name.starts_with("batch-"));
    let ancestry = ancestry::Git(None);
    if let Some(launch) = launch {
        if !ancestry.contains(head, launch)? {
            return Err("writer launch base is outside the pushed history".into());
        }
    }
    let pending = ancestry.pending(head, base, launch)?;
    let offline = || offline_check(head, &pending, writer);
    let probe = configured_output(
        Command::new("gh")
            .args([
                "pr",
                "list",
                "--state",
                "open",
                "--limit",
                "10000",
                "--json",
                "number,headRefName,headRefOid,isCrossRepository,body",
            ])
            .stdin(Stdio::null()),
        Duration::from_secs(15),
        require_success,
    );
    let Ok(probe) = probe else {
        return offline().map_err(str::to_owned);
    };
    let prs: Vec<Pull> =
        serde_json::from_slice(&probe.stdout).map_err(|_| "invalid open PR response")?;
    if prs.iter().any(|pr| !valid_oid(&pr.head_ref_oid)) {
        return Err("invalid open PR response".into());
    }
    if prs
        .iter()
        .any(|pr| pr.head_ref_name == branch && !pr.is_cross_repository)
    {
        prior_ci(branch, head)?;
    }
    for sha in prs
        .iter()
        .map(|pr| pr.head_ref_oid.as_str())
        .collect::<BTreeSet<_>>()
    {
        if git(&["cat-file", "-e", &format!("{sha}^{{commit}}")]).is_err()
            && git(&["fetch", "--quiet", "origin", sha]).is_err()
        {
            return offline().map_err(str::to_owned);
        }
    }

    let remote_oid = remote_oid.to_ascii_lowercase();
    let (own, foreign): (Vec<_>, Vec<_>) = prs.iter().partition(|pr| {
        !branch.is_empty()
            && pr.head_ref_name == branch
            && pr.head_ref_oid == remote_oid
            && !pr.is_cross_repository
    });
    let body = match own.as_slice() {
        [pr] => pr.body.as_deref().unwrap_or_default(),
        _ => "",
    };
    let recorded = parts::recorded(branch, body);
    let heads: BTreeSet<_> = foreign.iter().map(|pr| pr.head_ref_oid.as_str()).collect();
    let unfolded: BTreeSet<_> = foreign
        .iter()
        .filter(|pr| {
            !recorded.contains(&(Some(pr.number), pr.head_ref_oid.clone()))
                && !recorded.contains(&(None, pr.head_ref_oid.clone()))
        })
        .map(|pr| pr.head_ref_oid.as_str())
        .collect();
    let folded = heads.difference(&unfolded).copied().collect();
    ancestry
        .check(head, &pending, &heads, &folded, writer, |line| {
            eprintln!("{line}")
        })
        .map_err(str::to_owned)
}

/// Writer merge boundaries still apply when no PR snapshot can be fetched.
fn offline_check(
    head: &str,
    pending: &[(String, String)],
    writer: bool,
) -> Result<i32, &'static str> {
    eprintln!(
        "pre-push: open PR merge check skipped (network/gh unavailable); local trailer gate passed"
    );
    ancestry::Git(None).check(
        head,
        pending,
        &BTreeSet::new(),
        &BTreeSet::new(),
        writer,
        |line| eprintln!("{line}"),
    )
}

/// Bound the query without dropping Git's hook-local repository settings.
fn configured_output(
    command: &mut Command,
    timeout: Duration,
    finish: impl FnOnce(Output) -> io::Result<Output>,
) -> io::Result<Output> {
    let deadline = Instant::now() + timeout;
    capture_until(
        command,
        Some((deadline, deadline)),
        &mut false,
        false,
        finish,
    )
}

/// A command which has no meaningful negative status must succeed.
fn require_success(output: Output) -> io::Result<Output> {
    if output.status.success() {
        Ok(output)
    } else {
        Err(io::Error::other("command failed"))
    }
}
