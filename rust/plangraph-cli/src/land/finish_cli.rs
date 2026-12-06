//! The flags of `plangraph land-train finish` (configuration from flags and the environment only).
use super::finish::{finish, Finish, RealHost, USAGE};
use super::finish_row::{deploy_ref, plain_text};
use std::path::{Path, PathBuf};
use std::time::Duration;

const DEFAULT_BY: &str = "written by plangraph land-train finish";
const DEFAULT_DATA_WORKFLOW: &str = "router-tests.yml";
const DEFAULT_DATA_DEADLINE: Duration = Duration::from_secs(1800);

pub fn run_cli(args: &[String]) -> Result<Vec<String>, String> {
    let f = parse(args, &|name| std::env::var(name).ok())?;
    finish(&f, &mut RealHost)
}

fn usage(problem: &str) -> String {
    format!("usage: {USAGE}\n{problem}")
}

fn command(raw: Option<String>) -> Vec<String> {
    raw.map(|cmd| cmd.split_whitespace().map(str::to_owned).collect())
        .unwrap_or_default()
}

fn directory(raw: &str, flag: &str) -> Result<PathBuf, String> {
    // The keeper CLI runs from its own checkout: every path it gets is absolute.
    Path::new(raw)
        .canonicalize()
        .map_err(|e| usage(&format!("{flag} {raw}: {e}")))
}

pub(super) fn parse(
    args: &[String],
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Finish, String> {
    let mut flags = std::collections::BTreeMap::new();
    let (mut deploys, mut apply) = (Vec::new(), false);
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--apply" => apply = true,
            "--deploy" => {
                let spec = it.next().ok_or_else(|| usage("--deploy needs a value"))?;
                deploys.push(deploy_ref(spec).map_err(|e| usage(&e))?);
            }
            flag @ ("--pr" | "--previous-main" | "--data-repo" | "--repo" | "--note" | "--by"
            | "--project" | "--keeper-router" | "--keeper-l1" | "--data-workflow"
            | "--data-deadline") => {
                let value = it
                    .next()
                    .ok_or_else(|| usage(&format!("{flag} needs a value")))?;
                flags.insert(&flag[2..], value.clone());
            }
            other => return Err(usage(&format!("unknown argument {other}"))),
        }
    }
    let need = |key: &str| {
        flags
            .get(key)
            .cloned()
            .ok_or_else(|| usage(&format!("missing --{key}")))
    };
    let pr = need("pr")?
        .parse()
        .map_err(|_| usage("--pr must be a number"))?;
    let previous_main = need("previous-main")?;
    if previous_main.len() != 40 || !previous_main.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(usage("--previous-main must be a full 40-hex commit"));
    }
    let by = flags
        .get("by")
        .cloned()
        .unwrap_or_else(|| DEFAULT_BY.into());
    for (flag, text) in [
        ("--by", Some(&by)),
        ("--note", flags.get("note")),
        ("--project", flags.get("project")),
    ] {
        if let Some(text) = text {
            plain_text(flag, text).map_err(|e| usage(&e))?;
        }
    }
    let keeper_router = command(
        flags
            .get("keeper-router")
            .cloned()
            .or_else(|| env("PG_LAND_KEEPER_ROUTER")),
    );
    let keeper_l1 = command(
        flags
            .get("keeper-l1")
            .cloned()
            .or_else(|| env("PG_LAND_KEEPER_L1")),
    );
    if keeper_router.is_empty() {
        return Err(usage(
            "the router-role keeper command is missing (--keeper-router or PG_LAND_KEEPER_ROUTER)",
        ));
    }
    if !deploys.is_empty() && keeper_l1.is_empty() {
        return Err(usage(
            "--deploy needs the l1-role keeper command (--keeper-l1 or PG_LAND_KEEPER_L1)",
        ));
    }
    let data_deadline = match flags.get("data-deadline") {
        Some(raw) => Duration::from_secs(
            raw.parse()
                .ok()
                .filter(|&n: &u64| n > 0)
                .ok_or_else(|| usage("--data-deadline must be positive seconds"))?,
        ),
        None => DEFAULT_DATA_DEADLINE,
    };
    Ok(Finish {
        pr,
        previous_main: previous_main.to_ascii_lowercase(),
        repo: directory(flags.get("repo").map_or(".", String::as_str), "--repo")?,
        data_repo: directory(&need("data-repo")?, "--data-repo")?,
        deploys,
        note: flags.get("note").cloned(),
        by,
        project: flags.get("project").cloned(),
        keeper_router,
        keeper_l1,
        data_workflow: flags
            .get("data-workflow")
            .cloned()
            .or_else(|| env("PG_LAND_DATA_WORKFLOW"))
            .unwrap_or_else(|| DEFAULT_DATA_WORKFLOW.into()),
        data_deadline,
        apply,
    })
}
