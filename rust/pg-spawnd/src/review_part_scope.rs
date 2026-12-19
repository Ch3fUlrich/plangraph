//! Resolve pinned review inputs and attach one manifest scope to a prepared seat.
use crate::{
    errors::{RefusalKind, ToolError},
    launch::LaunchSpec,
    placement::{parameter, Args},
};
use pg_worker_core::{
    review_split::{self as core, ReviewLimits, ReviewManifest, ReviewPlan},
    run::{record_io::atomic_write_private, scrub::resolve_commit_sha},
    workspace_resolver::{ensure_commit, git_command},
};
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

pub(crate) struct ScopePlan {
    pub plan: ReviewPlan,
    pub limits: ReviewLimits,
    pub policy: Value,
    pub inline: bool,
    pub reused: Vec<Value>,
}

pub(crate) struct PartDispatch<'a> {
    pub group: &'a str,
    pub manifest: &'a ReviewManifest,
    pub digest: &'a str,
    pub index: usize,
    pub bytes: &'a [u8],
    pub inline: bool,
}

impl PartDispatch<'_> {
    /// Persist the exact part assignment without storing its patch in the run record.
    pub(crate) fn record(&self) -> Value {
        json!({
            "seat_group": self.group, "index": self.index+1, "total": self.manifest.parts.len(),
            "paths": self.manifest.parts[self.index].paths,
            "name": self.manifest.parts[self.index].name,
            "manifest_digest": self.digest, "patch_digest": self.manifest.parts[self.index].digest,
            "base": self.manifest.base, "head": self.manifest.head, "patch_bytes": self.bytes.len(),
        })
    }
}

struct Range {
    root: PathBuf,
    base: String,
    head: String,
}

fn resolve(reference: &Value) -> Result<Range, ToolError> {
    if let Some(id) = reference["repo_id"].as_str() {
        let repos = crate::prompt::repos();
        let repo = repos
            .get(id)
            .ok_or_else(|| parameter("unknown review repository"))?;
        let pin = |key: &str| {
            let sha = reference[key]
                .as_str()
                .ok_or_else(|| parameter("missing review commit"))?;
            ensure_commit(repo, sha, Duration::from_secs(10))
                .map_err(|_| parameter("review commit unavailable"))?;
            Ok::<_, ToolError>(sha.to_owned())
        };
        return Ok(Range {
            root: PathBuf::from(&repo.root),
            base: pin("base_sha")?,
            head: pin("head_sha")?,
        });
    }
    let root = reference["repo"]
        .as_str()
        .map(PathBuf::from)
        .filter(|root| root.is_absolute())
        .ok_or_else(|| parameter("invalid review repository"))?;
    let pin = |key: &str| {
        reference[key]
            .as_str()
            .and_then(|rev| resolve_commit_sha(&root, rev))
            .ok_or_else(|| parameter("review commit unavailable"))
    };
    let (base, head) = (pin("base")?, pin("head")?);
    Ok(Range { root, base, head })
}

fn refuse(message: String) -> ToolError {
    ToolError::Refused {
        kind: RefusalKind::Spawn,
        message,
        legs: vec![],
    }
}

/// Read the requested path scope for either single or joint split planning.
fn scoped_paths(reference: &Value) -> Result<Option<Vec<String>>, ToolError> {
    reference
        .get("paths")
        .map(|value| serde_json::from_value(value.clone()))
        .transpose()
        .map_err(|_| parameter("invalid review path scope"))
}

/// Reject binary or omitted evidence and check both blobs for key blocks before inlining.
fn require_inline_safe(root: &Path, files: &[core::MeasuredPatch]) -> Result<(), ToolError> {
    use pg_worker_core::workspace_resolver::git_output_until;
    use std::time::Instant;
    for file in files {
        if file.omitted {
            return Err(refuse(format!(
                "{}: omitted patch requires repository tools",
                file.paths.join(" -> ")
            )));
        }
        if core::has_git_binary_patch(&file.bytes) {
            return Err(refuse(format!(
                "{}: binary patch requires repository tools",
                file.paths.join(" -> ")
            )));
        }
        let text = String::from_utf8_lossy(&file.bytes);
        if !text.lines().any(|line| line.starts_with("@@ ")) {
            continue;
        }
        let (old, new) = text
            .lines()
            .find_map(|line| line.strip_prefix("index "))
            .and_then(|line| line.split_whitespace().next())
            .and_then(|line| line.split_once(".."))
            .ok_or_else(|| parameter("review patch lacks blob identities"))?;
        for blob in [old, new] {
            if !blob.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err(parameter("invalid review blob identity"));
            }
            if blob.bytes().all(|byte| byte == b'0') {
                continue;
            }
            let mut command = git_command(root);
            command.args(["--no-replace-objects", "cat-file", "blob", blob]);
            let (status, bytes) = git_output_until(
                &mut command,
                Instant::now() + Duration::from_secs(10),
                64 * 1024 * 1024,
            )
            .map_err(|_| parameter("review blob could not be checked before inlining"))?;
            if !status.success() {
                return Err(parameter(
                    "review blob could not be checked before inlining",
                ));
            }
            if String::from_utf8_lossy(&bytes)
                .lines()
                .any(|line| line.contains("-----BEGIN ") && line.contains("PRIVATE KEY-----"))
            {
                return Err(refuse("private key patch requires repository tools".into()));
            }
        }
    }
    Ok(())
}

/// Plan supplied diff evidence within the selected leg's scope limits.
pub(crate) fn plan(
    args: &Args,
    leg: &Value,
    launch: &LaunchSpec,
) -> Result<Option<ScopePlan>, ToolError> {
    let mut reference = args["card"]["diff_ref"].clone();
    if !reference.is_object() {
        return Ok(None);
    }
    let prompt = launch.prompt.as_deref().unwrap_or("");
    let (prompt, adapter_inlined) = prompt
        .split_once("\n\n=== INLINE DIFF ")
        .map_or((prompt, false), |(prefix, _)| (prefix, true));
    let effective = crate::prompt::effective_prompt_leg(leg, launch);
    let mandatory = crate::prompt::is_inline_only(&effective);
    let repository_tools = crate::cli_review::eligible(&effective);
    let inline = mandatory
        || launch.split_inline_diff
        || adapter_inlined
        || (!repository_tools && crate::prompt::configured_mode("review") == "on");
    if repository_tools && !inline && reference["repo_id"].is_null() {
        if reference["base"].is_null() {
            if reference["base_sha"].is_null() {
                return Ok(None);
            }
            reference["base"] = reference["base_sha"].clone();
        }
        if reference["repo"].is_null() {
            reference["repo"] = json!(launch.cwd);
        }
        if reference["head"].is_null() {
            reference["head"] = json!(reference["head_sha"].as_str().unwrap_or("HEAD"));
        }
    }
    let range = resolve(&reference);
    // The ordinary CLI review validates its own checkout and references.
    if range.is_err()
        && repository_tools
        && !inline
        && args["card"]["review_parts"] != true
        && reference["repo_id"].is_null()
        && reference["paths"].is_null()
    {
        return Ok(None);
    }
    let range = range?;
    let scope = scoped_paths(&reference)?;
    let files =
        core::measure_review_patches(&range.root, &range.base, &range.head, scope.as_deref())
            .map_err(parameter)?;
    let policy = core::configured_review_parts();
    let limits = ReviewLimits::from_policy(&policy, &effective);
    let plan = core::plan_review_parts(
        &range.base,
        &range.head,
        &files,
        limits,
        &effective,
        prompt,
        inline,
        mandatory,
    )
    .map_err(refuse)?;
    if launch.split_inline_diff && plan.manifest.parts.is_empty() {
        return Err(refuse("review split has no changed files".into()));
    }
    if inline
        && (launch.split_inline_diff
            || plan.manifest.parts.len() > 1
            || files.iter().any(|file| file.omitted))
    {
        require_inline_safe(&range.root, &files)?;
    }
    Ok(
        (launch.split_inline_diff || plan.manifest.parts.len() > 1).then_some(ScopePlan {
            plan,
            limits,
            policy,
            inline,
            reused: vec![],
        }),
    )
}

/// Fix one manifest for all required families using the most restrictive leg limits.
pub(crate) fn joint_plan(args: &Args, legs: &[Value]) -> Result<ScopePlan, ToolError> {
    let policy = core::configured_review_parts();
    if legs.iter().any(|leg| leg["tool_mode"] != "tools") {
        return Err(parameter(
            "split review requires repository-capable family slots",
        ));
    }
    let combined = legs
        .iter()
        .map(|leg| ReviewLimits::from_policy(&policy, leg))
        .reduce(ReviewLimits::restrict)
        .ok_or_else(|| parameter("split review has no admitted families"))?;
    let plan = plan_joint_range(args, combined)?;
    Ok(ScopePlan {
        plan,
        limits: combined,
        policy,
        inline: false,
        reused: vec![],
    })
}

/// Preview the pinned manifest from local Git objects before creating any reviewer seat.
pub(crate) fn preview(args: &Args) -> Result<Value, ToolError> {
    let limits = core::preview_limits(&core::configured_review_parts());
    let plan = plan_joint_range(args, limits)?;
    Ok(json!({
        "status":"dry_run", "passed":false, "manifest_digest":plan.manifest.digest(),
        "manifest":plan.manifest, "seats":[], "planning_limits":"configured"
    }))
}

/// Build the scopes shared by the direct preview and the routed family slots.
fn plan_joint_range(args: &Args, combined: ReviewLimits) -> Result<ReviewPlan, ToolError> {
    let reference = &args["card"]["diff_ref"];
    let range = resolve(reference)?;
    let scope = scoped_paths(reference)?;
    let files =
        core::measure_review_patches(&range.root, &range.base, &range.head, scope.as_deref())
            .map_err(parameter)?;
    let mut plan = core::plan_review_parts(
        &range.base,
        &range.head,
        &files,
        combined,
        &Value::Null,
        "",
        false,
        false,
    )
    .map_err(refuse)?;
    if plan.manifest.parts.len() < 2 && !files.iter().any(|file| file.omitted) {
        return Err(parameter("split review requires multiple scopes"));
    }
    plan.manifest.criteria_digest = args["card"]["review_criteria_digest"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| core::digest(args["prompt"].as_str().unwrap_or("").as_bytes()));
    let criteria = args["prompt"].as_str().unwrap_or("");
    let checkout = args["card"]["review_checkout"]
        .as_str()
        .map(Path::new)
        .unwrap_or(&range.root);
    core::add_integration_parts(&mut plan, checkout, &files, criteria, scope.as_deref());
    Ok(plan)
}

/// Prepare a patch prompt after workspace isolation, so the reviewer can see the artifact.
pub(crate) fn attach(
    part: &PartDispatch<'_>,
    launch: &mut LaunchSpec,
    leg: &Value,
    run_id: &str,
    dry: bool,
) -> Result<(), ToolError> {
    let scope = &part.manifest.parts[part.index];
    let banner = core::group_banner(part.index + 1, part.manifest.parts.len(), &scope.paths);
    if part.inline {
        let effective = crate::prompt::effective_prompt_leg(leg, launch);
        if part.bytes.len() > core::diff_cap(&effective) {
            return Err(refuse(
                "prompt_too_large: scoped inline patch exceeds byte limit".into(),
            ));
        }
        let prompt = launch
            .prompt
            .as_deref()
            .ok_or_else(|| parameter("missing prepared review prompt"))?;
        let payload = core::escape_payload(part.bytes);
        let updated = core::format_review_prompt(
            prompt,
            crate::prompt::is_inline_only(&effective),
            Some(&banner),
            &payload,
        );
        crate::prompt::check_prepared_prompt(launch, &updated)?;
        return crate::prompt_prefix::rewrite(launch, updated)
            .map_err(|_| parameter("unsafe review prompt carrier"));
    }
    let path = format!("out/plangraph-review-{run_id}.patch");
    if !dry {
        let observed = crate::cli_review::git(&launch.cwd, &["rev-parse", "HEAD"])?;
        if observed != part.manifest.head {
            return Err(parameter(
                "review patch checkout moved since manifest planning",
            ));
        }
        write_patch(&launch.cwd, &path, part.bytes)?;
    }
    let mut prefix = format!("{banner}Pinned review head {}. Read your assigned evidence with one plain command: cat {path}\nUse one plain command per shell call, without pipes or chained commands.\n", part.manifest.head);
    if scope.name.as_deref() == Some("file-summary") {
        prefix.push_str(&core::escape_payload(part.bytes));
        prefix.push_str("Use the pinned checkout to inspect this file if needed.\n");
    }
    // The manifest stays in the group receipt. Putting its full path map in
    // every seat makes prompt admission depend on unrelated review scopes.
    prefix.push_str(&format!("Review manifest: {}\n", part.digest));
    prefix.push_str("Echo the exact HEAD, list FILES READ, give TEST-GAMING, and finish with the review verdict.\n\n");
    crate::prompt_prefix::prepend(launch, &prefix)
        .map_err(|_| parameter("unsafe review prompt carrier"))?;
    let text = launch.prompt.as_deref().unwrap_or("");
    crate::prompt::check_prepared_prompt(launch, text)
}

fn write_patch(root: &Path, relative: &str, bytes: &[u8]) -> Result<(), ToolError> {
    if !git_command(root)
        .args(["check-ignore", "--quiet", "--", relative])
        .status()
        .is_ok_and(|status| status.success())
    {
        return Err(parameter(
            "review checkout does not ignore the patch artifact",
        ));
    }
    let output = root.join("out");
    match std::fs::create_dir(&output) {
        Ok(()) => {}
        Err(error)
            if error.kind() == std::io::ErrorKind::AlreadyExists
                && std::fs::symlink_metadata(&output).is_ok_and(|meta| meta.is_dir()) => {}
        Err(_) => return Err(parameter("review patch directory is unavailable")),
    }
    atomic_write_private(&root.join(relative), bytes)
        .map_err(|_| parameter("could not write review patch"))
}

#[cfg(test)]
#[path = "review_part_scope_tests.rs"]
mod tests;
