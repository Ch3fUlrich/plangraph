//! Review command arguments and durable writer-run range selection.
use super::{part_items, resolve_state_dir, ReviewArgs, DEFAULT_WAIT_SECONDS};
use crate::review_git::{advisory_base, writer_run_range};
use std::path::{Path, PathBuf};

/// Show review routing and attended handoff options.
pub fn usage() -> &'static str {
    "usage: plangraph review (--repo <path> --head <sha> [--base origin/main] | --run <writer-run>) [--previous-head <sha>] [--item <key>]... [--exclude-family FAMILY]... [--focus <file>] [--approval <path>] [--state <path>] [--wait <secs>] [--no-fetch] [--dry-run] [--seats]\n       plangraph review --report [--state <path>] [--head <sha>]\n       plangraph review publish-seat --state <path> --run-id <id> --head <sha> --out <path>\n       plangraph review collect-fix --manifest <path> --out <path>"
}

/// Parse review options. Item-bound reviews must produce the required GO seats.
pub fn parse_args(args: &[String]) -> Result<Option<ReviewArgs>, String> {
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        return Ok(None);
    }
    let mut repo: Option<PathBuf> = None;
    let mut head: Option<String> = None;
    let mut base = None;
    let mut writer_run = None;
    let mut previous_head = None;
    let mut items: Vec<String> = Vec::new();
    let mut excluded_families = Vec::new();
    let mut focus: Option<PathBuf> = None;
    let mut approval: Option<PathBuf> = None;
    let mut state: Option<PathBuf> = None;
    let mut wait_s = DEFAULT_WAIT_SECONDS;
    let mut no_fetch = false;
    let mut dry_run = false;
    let mut seats = false;

    let mut i = 0;
    while i < args.len() {
        let flag = args[i].as_str();
        let next_val = |idx: &mut usize, name: &str| -> Result<String, String> {
            *idx += 1;
            args.get(*idx)
                .cloned()
                .ok_or_else(|| format!("missing value for {name}"))
        };
        match flag {
            "--repo" => repo = Some(PathBuf::from(next_val(&mut i, flag)?)),
            "--head" => head = Some(next_val(&mut i, flag)?),
            "--base" => base = Some(next_val(&mut i, flag)?),
            "--run" => writer_run = Some(next_val(&mut i, flag)?),
            "--previous-head" => previous_head = Some(next_val(&mut i, flag)?),
            "--item" => items.push(next_val(&mut i, flag)?),
            "--exclude-family" => {
                let family = next_val(&mut i, flag)?;
                if family.is_empty()
                    || family.starts_with('-')
                    || !family
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
                {
                    return Err("--exclude-family requires a family ID".into());
                }
                excluded_families.push(family.to_ascii_lowercase());
            }
            "--focus" => focus = Some(PathBuf::from(next_val(&mut i, flag)?)),
            "--approval" => approval = Some(PathBuf::from(next_val(&mut i, flag)?)),
            "--state" => state = Some(PathBuf::from(next_val(&mut i, flag)?)),
            "--wait" => {
                let raw = next_val(&mut i, flag)?;
                wait_s = raw
                    .parse::<u64>()
                    .map_err(|_| format!("invalid --wait value: {raw}"))?;
            }
            "--no-fetch" => no_fetch = true,
            "--dry-run" => dry_run = true,
            "--seats" => seats = true,
            other => return Err(format!("unknown argument: {other}\n{}", usage())),
        }
        i += 1;
    }

    let items = part_items(items)?;
    let seats = seats || writer_run.is_some() || !items.is_empty();
    let (repo, base, head) = if let Some(id) = &writer_run {
        if repo.is_some() || base.is_some() || head.is_some() {
            return Err("--run supplies the repository, base and head".into());
        }
        let state =
            resolve_state_dir(state.as_deref()).ok_or("review state directory unavailable")?;
        writer_run_range(&state, id)?
    } else {
        let head = head.ok_or_else(|| format!("--head is required\n{}", usage()))?;
        let base = match base {
            Some(base) => base,
            None if seats && items.is_empty() && approval.is_none() => {
                advisory_base(repo.as_deref().unwrap_or(Path::new(".")), &head)?
            }
            None => "origin/main".into(),
        };
        (repo.unwrap_or_else(|| PathBuf::from(".")), base, head)
    };
    Ok(Some(ReviewArgs {
        repo,
        head,
        base,
        previous_head,
        item: items.first().cloned(),
        items,
        excluded_families,
        focus,
        approval,
        state,
        wait_s,
        no_fetch,
        dry_run,
        seats,
        writer_checkout: writer_run.is_some(),
    }))
}
