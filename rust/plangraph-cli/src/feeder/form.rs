//! Read-only batch proposals from the same ready and live-run inventory as the feeder.
use super::{
    adapters::Keeper, deadline::Deadlines, selection, sources, workflow, Env, Policy, Transport,
};
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const USAGE: &str = "usage: plangraph batch form [--repo PATH] [--reviews PATH] [--policy PATH]";

/// Read the full eligible project inventory through the keeper's ready endpoint.
pub(super) fn ready(keeper: &impl Transport) -> Result<Value, String> {
    ready_for_project(keeper, "plangraph")
}

/// Read one project's complete ready inventory for planning or admission.
pub(super) fn ready_for_project(keeper: &impl Transport, project: &str) -> Result<Value, String> {
    keeper.call(
        &format!("ready?fmt=json&all=1&agent=1&project={project}"),
        None,
    )
}

/// Compose proposals using the same inventory and spawn card as the feeder.
fn propose(
    home: &Path,
    env: &Env,
    repo: &Path,
    reviews: &Path,
    policy: &Policy,
) -> Result<Value, String> {
    let state = home.join(".local/state/plangraph/feeder");
    let ready = ready(&Keeper { env })?;
    super::validate_ready(&ready)?;
    let runs = sources::runs(env, repo, &ready, &state, home, true)?;
    let (mut ready, mut skipped) = super::prepare_ready(&ready)?;
    ready["items"]
        .as_array_mut()
        .expect("validated items")
        .retain_mut(|item| {
            let key = item["key"].as_str().expect("validated key");
            match super::specs::write_set(repo, key) {
                Ok(Some(files)) => item["files"] = json!(files),
                Ok(None) => {}
                Err(reason) => {
                    skipped.push(json!({"item_key":key,"reason":reason}));
                    return false;
                }
            }
            true
        });
    build_proposals(&ready, &runs, repo, reviews, policy, skipped)
}

/// Render spawn cards using the selected feeder policy and the current inventory.
fn build_proposals(
    ready: &Value,
    runs: &[super::Run],
    repo: &Path,
    reviews: &Path,
    policy: &Policy,
    skipped: Vec<Value>,
) -> Result<Value, String> {
    let (batches, unbatched) = selection::form_batches(ready, runs, policy.batch_max_items)?;
    let repo = repo.to_str().ok_or("repo path must be UTF-8")?;
    let reviews = reviews.to_str().ok_or("review path must be UTF-8")?;
    let batches: Vec<_> = batches
        .iter()
        .map(|items| workflow::spawn_card(items, repo, reviews, policy))
        .collect();
    let unbatched: Vec<_> = unbatched.into_iter().map(|item| item.key).collect();
    Ok(json!({"batches": batches, "unbatched": unbatched, "skipped": skipped}))
}

/// Print eligible 5-to-20-item spawn cards without claiming, launching, or changing feeder state.
pub fn run(home: &Path, env: &Env, args: &[String]) -> i32 {
    let result = (|| {
        let mut repo = None;
        let mut reviews = None;
        let mut policy = None;
        let mut args = args.iter();
        while let Some(flag) = args.next() {
            let slot = match flag.as_str() {
                "--repo" if repo.is_none() => &mut repo,
                "--reviews" if reviews.is_none() => &mut reviews,
                "--policy" if policy.is_none() => &mut policy,
                _ => return Err(USAGE.into()),
            };
            *slot = Some(PathBuf::from(args.next().ok_or(USAGE)?));
        }
        let cwd = std::env::current_dir().map_err(|_| "cwd unavailable")?;
        let repo = cwd.join(repo.unwrap_or_default());
        let reviews = cwd.join(reviews.unwrap_or_else(|| repo.join("reviews")));
        let policy = super::runtime::load_policy(
            &policy.unwrap_or_else(|| repo.join("deploy/feeder/policy.toml")),
        )?;
        let now = Instant::now();
        let end = now + Duration::from_secs(super::TICK_WORK_SECS);
        let _deadline = Deadlines {
            work: end,
            launch: end,
            hard: end,
        }
        .install();
        propose(home, env, &repo, &reviews, &policy)
    })();
    match result {
        Ok(report) => {
            println!("{report}");
            0
        }
        Err(error) => {
            eprintln!("batch form: {error}");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Both roster size and token estimates come from the selected policy file.
    #[test]
    fn proposals_use_configured_batch_policy() {
        let repo = tempfile::tempdir().unwrap();
        let policy_path = repo.path().join("policy.toml");
        std::fs::write(
            &policy_path,
            "estimate_tokens = 123456\nbatch_max_items = 5\n",
        )
        .unwrap();
        let items: Vec<_> = (0..10)
            .map(|n| json!({"key":format!("demo:BATCH-{n}")}))
            .collect();
        let policy = super::super::runtime::load_policy(&policy_path).unwrap();
        let report = build_proposals(
            &json!({"items":items}),
            &[],
            repo.path(),
            repo.path(),
            &policy,
            vec![],
        )
        .unwrap();
        let batches = report["batches"].as_array().unwrap();
        assert_eq!(batches.len(), 2);
        for card in batches {
            assert_eq!(card["estimate_tokens"], 123456);
            assert_eq!(card["item_keys"].as_array().unwrap().len(), 5);
        }
    }
}
