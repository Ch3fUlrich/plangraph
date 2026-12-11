//! Read-only batch proposals from the same ready and live-run inventory as the feeder.
use super::{
    adapters::Keeper, deadline::Deadlines, selection, sources, workflow, Env, Policy, Transport,
};
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const USAGE: &str = "usage: plangraph batch form [--repo PATH] [--reviews PATH]";

/// Read the full eligible project inventory through the keeper's ready endpoint.
pub(super) fn ready(keeper: &impl Transport) -> Result<Value, String> {
    keeper.call("ready?fmt=json&all=1&agent=1&project=plangraph", None)
}

/// Compose proposals using the same inventory and spawn card as the feeder.
fn propose(home: &Path, env: &Env, repo: &Path, reviews: &Path) -> Result<Value, String> {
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
    let (batches, unbatched) = selection::form_batches(&ready, &runs)?;
    let repo = repo.to_str().ok_or("repo path must be UTF-8")?;
    let reviews = reviews.to_str().ok_or("review path must be UTF-8")?;
    let batches: Vec<_> = batches
        .iter()
        .map(|items| workflow::spawn_card(items, repo, reviews, &Policy::default()))
        .collect();
    let unbatched: Vec<_> = unbatched.into_iter().map(|item| item.key).collect();
    Ok(json!({"batches": batches, "unbatched": unbatched, "skipped": skipped}))
}

/// Print eligible 5-to-20-item spawn cards without claiming, launching, or changing feeder state.
pub fn run(home: &Path, env: &Env, args: &[String]) -> i32 {
    let result = (|| {
        let mut repo = None;
        let mut reviews = None;
        let mut args = args.iter();
        while let Some(flag) = args.next() {
            let slot = match flag.as_str() {
                "--repo" if repo.is_none() => &mut repo,
                "--reviews" if reviews.is_none() => &mut reviews,
                _ => return Err(USAGE.into()),
            };
            *slot = Some(PathBuf::from(args.next().ok_or(USAGE)?));
        }
        let cwd = std::env::current_dir().map_err(|_| "cwd unavailable")?;
        let repo = cwd.join(repo.unwrap_or_default());
        let reviews = cwd.join(reviews.unwrap_or_else(|| repo.join("reviews")));
        let now = Instant::now();
        let end = now + Duration::from_secs(super::TICK_WORK_SECS);
        let _deadline = Deadlines {
            work: end,
            launch: end,
            hard: end,
        }
        .install();
        propose(home, env, &repo, &reviews)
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
