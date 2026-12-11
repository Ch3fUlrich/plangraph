//! Execute one verified transition of the parallel train planner.
use super::admission::{self, Capacity};
use super::cli::{self, Build};
use super::go_verify::Replay;
use super::main_state::Answer;
use super::parallel::{self, Ci, Step, TrainState};
use super::tick_forge::{check_expected_head, publish_parallel, Forge, LandingForge};
use super::train::{BuildOpen, Freeze, Manifest, PartIn};
use super::{accept, build, combine, git, remerge, split};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
struct Request {
    trains: Vec<Train>,
    admission: Option<Capacity>,
    out: PathBuf,
    accept_dir: PathBuf,
    single_seat: Option<String>,
    grant_digest: String,
    snapshot_position: u64,
    #[serde(default)]
    attributes: String,
    #[serde(default)]
    protected: Vec<String>,
}

#[derive(Deserialize)]
struct Train {
    branch: String,
    head: String,
    ci: Ci,
    manifest: String,
    open: String,
    freeze: String,
    parts: String,
    result: String,
    resolution_log: Option<String>,
}

struct Ready<'a> {
    train: &'a Train,
    manifest: Manifest,
    replay: Replay,
}

/// Bind an observed train to its branch, frozen part selection and replayed Git tree.
fn load<'a>(repo: &Path, train: &'a Train, protected: &[String]) -> Result<Ready<'a>, String> {
    super::push::manifest_path(repo, &train.branch)?;
    let local = git::out(
        repo,
        &[
            "rev-parse",
            "--verify",
            &format!("refs/heads/{}", train.branch),
        ],
    )?;
    check_expected_head(&train.branch, &train.head, &local)?;
    let bytes = std::fs::read(&train.manifest).map_err(|e| format!("{}: {e}", train.manifest))?;
    let manifest: Manifest = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    check_expected_head(&train.branch, &train.head, &manifest.train_sha)?;
    if train.branch != format!("land/train-{}", manifest.build) {
        return Err(format!(
            "drive: {} does not name its manifest build",
            train.branch
        ));
    }
    let parts: Vec<PartIn> = cli::read(&train.parts)?;
    let open: BuildOpen = cli::read(&train.open)?;
    let freeze: Freeze = cli::read(&train.freeze)?;
    let result: build::BuildResult = cli::read(&train.result)?;
    cli::bind_artifacts(&open, &freeze, &manifest, &result)?;
    super::train::check_freeze(&open, &result.snapshot, &freeze)
        .map_err(|e| format!("drive: freeze refused: {e:?}"))?;
    if freeze.selection != parts {
        return Err(format!(
            "drive: {} parts differ from the freeze",
            train.branch
        ));
    }
    let adopted = train
        .resolution_log
        .as_ref()
        .map(|log| cli::adopted_from_log(log, &manifest.build))
        .transpose()?
        .unwrap_or_default();
    let delta = build::verify_manifest_with(repo, &manifest, &parts, &adopted, protected)?;
    build::verify_result(repo, &manifest.base, &result, Some(&manifest))?;
    Ok(Ready {
        train,
        manifest,
        replay: delta.go_replay(&bytes),
    })
}

/// Read the live main gate and act on the exact-head observations in CI completion order.
pub(super) fn run(home: &Path, flags: &BTreeMap<String, String>) -> Result<Vec<String>, String> {
    let need = |key: &str| {
        flags
            .get(key)
            .ok_or_else(|| format!("usage: drive requires --{key}"))
    };
    let repo = Path::new(need("repo")?);
    let request: Request = cli::read(need("request")?)?;
    let origin = git::out(repo, &["remote", "get-url", "origin"])?;
    let slug = crate::ci_watch::github::repository(&origin)?;
    let (repo_id, ledger) = super::main_gh::repo_and_ledger(home, Some(&slug), "main")?;
    let matrix = super::main_gh::matrix_from_toml(super::main_gh::MATRIX)?;
    let main = super::main_gh::answer_for(repo_id, "main", ledger, &matrix);
    let dir = git::out(
        repo,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    let state = Path::new(&dir).join("plangraph");
    std::fs::create_dir_all(&state).map_err(|e| e.to_string())?;
    let _lock = crate::atomic::try_lock(&state.join("train-tick.json"))
        .map_err(|e| format!("drive: lock: {e}"))?;
    let pace_path = state.join("train-pace.json");
    let mut pace = super::train_pace::Pace::read(&pace_path)?;
    let mut value = drive_with_pace(repo, &request, &main, Some((home, &mut pace)))?;
    pace.save(&pace_path)?;
    if request
        .admission
        .as_ref()
        .is_some_and(|admission| admission.publish)
        && matches!(
            value["action"].as_str(),
            Some("test_parallel" | "recover_red")
        )
    {
        let mut forge = Forge {
            gh: crate::ci_watch::github::Gh { repo: slug },
            check_home: home.into(),
        };
        publish_parallel(&mut value, |branch, manifest| {
            forge.require_main(&main.tip)?;
            for part in &manifest.parts {
                forge.require_part(part.pr, &part.head)?;
            }
            forge.require_joined(repo, manifest)?;
            forge.publish(repo, branch, &manifest.train_sha)
        })?;
    }
    Ok(vec![value.to_string()])
}

/// Execute the first transition and leave CI and the landing GO to their exact-head consumers.
#[cfg(test)]
fn drive(repo: &Path, request: &Request, main: &Answer) -> Result<Value, String> {
    drive_with_pace(repo, request, main, None)
}

/// Advance the first verified transition and persist the review wait of each exact train head.
fn drive_with_pace(
    repo: &Path,
    request: &Request,
    main: &Answer,
    mut pace: Option<(&Path, &mut super::train_pace::Pace)>,
) -> Result<Value, String> {
    super::train::require_open_main(&main.state).map_err(str::to_owned)?;
    let fetched = git::out(repo, &["rev-parse", "--verify", super::chain::MAIN_REF])?;
    cli::require_base_is_tip(&main.tip, &fetched)?;
    let mut ready = BTreeMap::new();
    let mut states = Vec::new();
    let mut heads = BTreeSet::new();
    let mut parked = Vec::new();
    for train in &request.trains {
        if !super::chain::full_sha(&train.head) {
            return Err(format!("drive: invalid head for {}", train.branch));
        }
        if git::is_ancestor(repo, &train.head, &main.tip)? {
            continue;
        }
        let verified = load(repo, train, &request.protected)?;
        if !heads.insert(&train.head) || ready.contains_key(&train.branch) {
            return Err(format!("drive: repeated train {}", train.branch));
        }
        let mut ci = train.ci.clone();
        if let Some((home, pace)) = &mut pace {
            match &train.ci {
                Ci::Green => {
                    pace.record(&train.head, true);
                    let accepted = super::delta::accepted_at(home, &train.head)?.is_some();
                    if pace.review_parked(&train.head, accepted, main.at) {
                        parked.push(json!({"branch":train.branch,"head":train.head,"reason":"review_stalled"}));
                        continue;
                    }
                    if !accepted {
                        ci = Ci::Running;
                    }
                }
                Ci::Red { hints, log } => {
                    pace.record(&train.head, false);
                    ci = pace.split(&train.head, hints, log);
                }
                Ci::Running => (),
            }
        }
        states.push(TrainState {
            name: train.branch.clone(),
            main_in: verified
                .replay
                .main_in
                .clone()
                .unwrap_or_else(|| verified.manifest.base.clone()),
            ci,
        });
        ready.insert(train.branch.clone(), verified);
    }
    let step = parallel::plan(&main.tip, &states)
        .into_iter()
        .next()
        .ok_or("drive: empty plan")?;
    let result = match step {
        Step::Wait => admit(repo, request, main, ready.values().map(|row| &row.manifest)),
        Step::Land { train } => {
            let ready = &ready[&train];
            Ok(
                json!({"action":"land","branch":train,"head":ready.manifest.train_sha,
                "manifest":ready.train.manifest,"replay":ready.replay}),
            )
        }
        Step::Remerge { train }
            if ready[&train]
                .manifest
                .parts
                .iter()
                .any(|p| p.own_base.is_some()) =>
        {
            let parts = combine::source_parts(std::slice::from_ref(&ready[&train].manifest))?;
            let candidate = rebuild(repo, request, main, parts, &[])?;
            Ok(json!({"action":"test_parallel","candidates":[candidate]}))
        }
        Step::Remerge { train } => remerge_one(repo, request, main, &ready[&train]),
        Step::Combine { trains } => {
            let sources: Vec<_> = trains
                .iter()
                .map(|name| ready[name].manifest.clone())
                .collect();
            let parts = combine::combine_parts(&sources)?;
            let candidate = rebuild(repo, request, main, parts, &sources)?;
            Ok(json!({"action":"test_combination","sources":trains,"candidate":candidate}))
        }
        Step::DropPart { train, hints, log } => {
            let ready = &ready[&train];
            drop_parts(repo, request, main, ready, &hints, &log)
        }
    };
    result.map(|mut result| {
        if !parked.is_empty() {
            result["parked"] = json!(parked);
        }
        result
    })
}

/// Start the next disjoint stacks only after previous trains need no other transition.
fn admit<'a>(
    repo: &Path,
    request: &Request,
    main: &Answer,
    active: impl Iterator<Item = &'a Manifest>,
) -> Result<Value, String> {
    let wait = || json!({"action":"wait","base":main.tip});
    let Some(capacity) = &request.admission else {
        return Ok(wait());
    };
    let manifests: Vec<_> = active.cloned().collect();
    let free = 2usize.saturating_sub(manifests.len());
    let active = combine::source_parts(&manifests)?;
    let ready: Vec<PartIn> = cli::read(&capacity.ready.to_string_lossy())?;
    let candidates = admission::select(
        repo,
        &main.tip,
        &ready,
        &active,
        capacity.free_hosts.min(free),
        capacity.free_runners.min(free),
    )?;
    if candidates.is_empty() {
        return Ok(wait());
    }
    let candidates = candidates
        .into_iter()
        .map(|parts| rebuild(repo, request, main, parts, &[]))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!({"action":"test_parallel","base":main.tip,"candidates":candidates}))
}

/// Run the existing remerge command with the source's proof inputs and emit one new candidate.
fn remerge_one(
    repo: &Path,
    request: &Request,
    main: &Answer,
    ready: &Ready<'_>,
) -> Result<Value, String> {
    let train = ready.train;
    let name = &ready.manifest.build;
    super::push::manifest_path(repo, &format!("land/train-{name}"))?;
    if name.contains('/') || name.contains('\\') {
        return Err("drive: invalid build name".into());
    }
    std::fs::create_dir_all(&request.out).map_err(|e| e.to_string())?;
    let out = request
        .out
        .join(format!("{name}-{}.manifest.json", main.tip));
    let mut flags = BTreeMap::from([
        ("repo".into(), repo.to_string_lossy().into_owned()),
        ("branch".into(), train.branch.clone()),
        ("main".into(), main.tip.clone()),
        ("manifest".into(), train.manifest.clone()),
        ("parts".into(), train.parts.clone()),
        ("open".into(), train.open.clone()),
        ("freeze".into(), train.freeze.clone()),
        ("result".into(), train.result.clone()),
        ("protected".into(), request.protected.join(",")),
        ("out".into(), out.to_string_lossy().into_owned()),
    ]);
    if let Some(log) = &train.resolution_log {
        flags.insert("resolution-log".into(), log.clone());
    }
    if request.protected.is_empty() {
        flags.remove("protected");
    }
    remerge::run(&flags)?;
    let next: Manifest = cli::read(&out.to_string_lossy())?;
    Ok(json!({"action":"test_remerge","branch":train.branch,"head":next.train_sha,"manifest":out}))
}

/// Rebuild split candidates using the same receipt checks and complete publication as a train tick.
fn drop_parts(
    repo: &Path,
    request: &Request,
    main: &Answer,
    ready: &Ready<'_>,
    hints: &[u64],
    log: &str,
) -> Result<Value, String> {
    let parts = combine::source_parts(std::slice::from_ref(&ready.manifest))?;
    let (mut session, initial) = split::Session::new(parts);
    let mut evicted = Vec::new();
    let mut candidates = Vec::new();
    for action in session.red(&initial.id, hints, log) {
        match action {
            split::Action::Evict { pr, head, .. } => evicted.push(json!({"pr":pr,"head":head})),
            split::Action::Freeze(candidate) => {
                candidates.push(rebuild(repo, request, main, candidate.parts, &[])?);
            }
            _ => (),
        }
    }
    Ok(
        json!({"action":"recover_red","branch":ready.train.branch,"evicted":evicted,
        "log":log,"candidates":candidates,"deferred":session.deferred()}),
    )
}

/// Publish a single complete rebased selection with its original part reviews.
fn rebuild(
    repo: &Path,
    request: &Request,
    main: &Answer,
    parts: Vec<PartIn>,
    sources: &[Manifest],
) -> Result<Value, String> {
    let digest = serde_json::to_vec(&(&main.tip, &parts, sources)).map_err(|e| e.to_string())?;
    let name = format!("drive-{:x}", Sha256::digest(digest));
    let b = Build {
        repo: repo.to_owned(),
        base: main.tip.clone(),
        name: name.clone(),
        parts,
        accept: accept::AcceptGate::new(
            request.accept_dir.clone(),
            request
                .single_seat
                .as_deref()
                .unwrap_or(accept::DEFAULT_SINGLE_SEAT),
        ),
        attributes: request.attributes.clone(),
        cap: None,
        out: request.out.clone(),
        branch: format!("land/train-{name}"),
        resolutions: Vec::new(),
        protected: request.protected.clone(),
        open: BuildOpen {
            build: name.clone(),
            base: main.tip.clone(),
            policy_version: git::POLICY_VERSION.into(),
            grant_digest: request.grant_digest.clone(),
            snapshot_position: request.snapshot_position,
        },
    };
    let path = b.out.join(format!("{name}.manifest.json"));
    let reference = format!("refs/heads/{}", b.branch);
    if git::require_absent_ref(repo, &reference).is_ok() {
        if sources.is_empty() {
            cli::build_scheduled_train(&b, &main.state, &main.tip, sources)?;
        } else {
            cli::build_combined_train(&b, &main.state, &main.tip, sources)?;
        }
    }
    let manifest: Manifest = cli::read(&path.to_string_lossy())?;
    check_expected_head(
        &b.branch,
        &manifest.train_sha,
        &git::out(repo, &["rev-parse", "--verify", &reference])?,
    )?;
    let parts = combine::source_parts(std::slice::from_ref(&manifest))?;
    if manifest.base != main.tip || manifest.build != name || parts.len() != b.parts.len() {
        return Err(format!(
            "drive: {name} does not match the complete replacement selection"
        ));
    }
    build::verify_manifest_with(repo, &manifest, &b.parts, &b.resolutions, &b.protected)?;
    Ok(json!({"branch":b.branch,"head":manifest.train_sha,"manifest":path}))
}

#[cfg(test)]
#[path = "driver_tests.rs"]
mod tests;
