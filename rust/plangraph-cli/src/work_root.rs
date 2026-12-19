//! Resolve the selected host's checkout directory and inspect legacy locations.
use pg_worker_core::work_copies::{self, local_host, project_usage, Owner, Registry, WorkCopy};
use pg_worker_core::work_disks::{self, CheckoutKind};
use std::path::PathBuf;

const USAGE: &str = "usage: plangraph work-root --project ID --kind runs|clones|trains|review | --outside DIRECTORY... | --copies | --reconcile | --usage | --attach REPO PATH REV | --detach REPO PATH";

/// Print a managed checkout directory or list work copies outside it in the supplied inventory.
pub(crate) fn run(args: &[String]) -> i32 {
    match execute(args) {
        Ok(outside) => i32::from(outside),
        Err(error) => {
            eprintln!("plangraph work-root: {error}");
            2
        }
    }
}

fn execute(args: &[String]) -> Result<bool, String> {
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let selected = || work_disks::required_work_root().map_err(|error| error.to_string());
    match args.as_slice() {
        ["--copies"] => {
            print_copies(registry()?.list().map_err(|error| error.to_string())?)?;
            Ok(false)
        }
        ["--usage"] => {
            let rows = registry()?.list().map_err(|error| error.to_string())?;
            for row in project_usage(&rows) {
                println!(
                    "{}",
                    serde_json::to_string(&row).map_err(|error| error.to_string())?
                );
            }
            Ok(false)
        }
        ["--reconcile"] => {
            let host = local_host().map_err(|error| error.to_string())?;
            let roots: Vec<_> = work_disks::configured_roots().collect();
            if roots.is_empty() {
                return Err("no host work roots configured".into());
            }
            let changes = registry()?
                .reconcile(&host, &roots)
                .map_err(|error| error.to_string())?;
            let drift = !changes.is_empty();
            print_copies(changes)?;
            Ok(drift)
        }
        ["--attach", repo, path, revision] => {
            let path = std::path::Path::new(path);
            work_copies::attach(
                std::path::Path::new(repo),
                path,
                revision,
                Owner {
                    kind: CheckoutKind::Runs,
                    run_id: path.file_name().and_then(std::ffi::OsStr::to_str),
                    item_keys: &[],
                },
            )
            .map_err(|error| error.to_string())?;
            Ok(false)
        }
        ["--detach", repo, path] => {
            work_copies::detach(std::path::Path::new(repo), std::path::Path::new(path))
                .map_err(|error| error.to_string())?;
            Ok(false)
        }
        ["--project", project, "--kind", kind] => {
            let kind = CheckoutKind::parse(kind).ok_or(USAGE)?;
            let root = work_disks::prepare_project_root(&selected()?, project, kind)
                .map_err(|error| error.to_string())?;
            println!(
                "{}",
                pg_worker_core::workspace_launch::git_worktree_path(&root).display()
            );
            Ok(false)
        }
        ["--outside", dirs @ ..] if !dirs.is_empty() => {
            let dirs: Vec<_> = dirs.iter().map(PathBuf::from).collect();
            let roots: Vec<_> = work_disks::configured_roots().collect();
            if roots.is_empty() {
                return Err("no host work roots configured".into());
            }
            let outside =
                work_disks::outside_work_roots(&roots, &dirs).map_err(|error| error.to_string())?;
            for path in &outside {
                println!("{}", path.display());
            }
            Ok(!outside.is_empty())
        }
        _ => Err(USAGE.into()),
    }
}

/// Require an explicitly configured registry for fleet inventory commands.
fn registry() -> Result<Registry, String> {
    Registry::configured()
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "work-copy registry is unconfigured".into())
}

/// Print one JSON record per copy for scripts and fleet diagnostics.
fn print_copies(rows: Vec<WorkCopy>) -> Result<(), String> {
    for row in rows {
        println!(
            "{}",
            serde_json::to_string(&row).map_err(|error| error.to_string())?
        );
    }
    Ok(())
}
