//! `plangraph land-train`: build a train from READY parts, verify one, and report left-out parts.
use super::build::{self, BuildInput, BuildResult};
use super::git::POLICY_VERSION;
use super::main_gh;
use super::main_state::State;
use super::resolve::{self, Adopted, Append, Outcome, Refusal};
use super::train::{check_freeze, require_open_main, BuildOpen, Freeze, Manifest, PartIn};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

const USAGE: &str = "usage:\n  plangraph land-train build --repo DIR --base SHA --name NAME --parts FILE --accept-dir DIR [--single-seat LEGS] [--combine MANIFESTS.json] --grant-digest D --snapshot-position N [--attributes FILE] [--cap N] [--resolution-log FILE] [--protected PREFIXES] [--out DIR] [--branch NAME]\n  plangraph land-train attribute-failure --repo DIR --manifest FILE --run ID --attempt N --base SHA --name NAME --parts OUTPUT --accept-dir DIR --grant-digest D --snapshot-position N\n  plangraph land-train push --repo DIR --branch land/train-NAME\n  plangraph land-train waiting --repo DIR [--accept-dir DIR] [--single-seat LEGS]\n  plangraph land-train review-queued --repo DIR --head SHA --accept-dir DIR [--single-seat LEGS]\n  plangraph land-train alpha --repo DIR --head REV [--publish yes]\n  plangraph land-train alpha --accepted --repo DIR --config FILE\n  plangraph land-train tick --repo DIR --config FILE\n  plangraph land-train drive --repo DIR --request FILE\n  plangraph land-train plan --main SHA --trains FILE\n  plangraph land-train remerge --main SHA --repo DIR --branch NAME --manifest FILE --parts FILE --open FILE --freeze FILE --result FILE --out FILE\n  plangraph land-train verify|review|admit --repo DIR --manifest FILE --parts FILE --open FILE --freeze FILE --result FILE [--resolution-log FILE] [--protected PREFIXES] [--delta-out FILE] [--replay-out FILE]\n  review requires --item KEY; admit requires --item KEY --review-run ID\n\
  plangraph land-train check-chain --repo DIR --head SHA --heads FILE [--branch land/train-NAME]\n\
  plangraph land-train replay-prior-ci --repo DIR --branch NAME --head SHA\n\
  plangraph land-train deploy-plan --repo DIR (--manifest FILE | --base SHA --head SHA) [--role-hosts H=R+R,..] [--hosts FILE] [--authorized-hosts A,B] [--probe-cmd CMD | --probe hosts] [--declared FILE] [--blockers-out FILE] [--plan-out FILE]\n\
  plangraph land-train deploy-apply --plan FILE --landed-head SHA --state FILE [--mode dry-run|apply] [--go-evidence FILE] [--hosts FILE] [--row-cmd TEMPLATE] [--repo DIR] [--repo-id ID]\n\
  plangraph land-train deploy-guard --repo DIR [--base SHA] [--refresh yes|no] [--hosts FILE] [--deploy-ledgers DIR]\n\
  plangraph land-train deploy-host --op check|install|read|disable --unit UNIT --repo CHECKOUT --rev SHA\n\
  plangraph land-train deploy-train --base SHA --merge SHA --train-head SHA [--repo DIR] [--state-dir DIR] [--plan FILE] [--go-evidence FILE] [--rollout-handoff FILE] (PG_LAND_DEPLOY=apply|off)\n\
  plangraph land-train fold-docs --repo-dir DIR [--check 1 | --measure BASE..HEAD | --train PR --base SHA --merge SHA]\n\
  plangraph land-train require-full-stamp --repo DIR --repo-id ID --head SHA --host H --run-id R --job-id J --sha256 D (PG_LANDING_HOSTS names the registry)\n\
  plangraph land-train go-verify --evidence FILE\n  plangraph land-train go-collect (verify proof arguments) --pr N --ci-run ID --attempt N --data-repo DIR --evidence-out FILE [--item KEY --review-run ID]\n\
  plangraph land-train go-publish (verify proof arguments) --pr N --ci-run ID --attempt N --data-repo DIR --accept-dir DIR --item KEY --review-run ID [--apply yes]\n\
  plangraph land-train keeper-schema --repo DIR --base SHA --head SHA [--go-statement TEXT --pr N --slug OWNER/NAME]\n\
  plangraph land-train require-migration --repo DIR --base SHA --head SHA --body-file FILE\n\
  plangraph land-train merge-body --repo DIR --manifest FILE --seat-records DIR [--review-runs FILE] [--check BODYFILE]\n\
  plangraph land-train cut --repo DIR --base REV --branch NAME --commits A,B\n\
  plangraph land-train cut-check --repo DIR --base REV --head REV\n\
  plangraph land-train check --repo DIR --base REV --head REV\n\
  plangraph land-train join-check --repo DIR --train-head REV --batch-base REV --batch-head REV\n\
  plangraph land-train finish --pr N --previous-main SHA --data-repo DIR [--deploy host=H,unit=U]... [--apply]   (GO row, data PR, deploy evidence, merge-close; see land/finish.rs)\n\
parts FILE: JSON array of {pr, head, parent: {pr, head} | null, receipt: {run_id, head}} in selection order (the registrar's READY entries)\n\
resolution log FILE: {\"writers\": {build: writer}, \"log\": [[append, result], ...]}; adopted results come from its replay";

#[derive(Clone)]
pub struct Build {
    pub repo: PathBuf,
    pub base: String,
    pub name: String,
    pub parts: Vec<PartIn>,
    pub accept: super::accept::AcceptGate,
    pub attributes: String,
    pub cap: Option<usize>,
    pub out: PathBuf,
    pub branch: String,
    pub resolutions: Vec<Adopted>,
    pub protected: Vec<String>,
    /// `land_build_open`: policy version, base, grant digest and the snapshot position, fixed before building.
    pub open: BuildOpen,
}

/// The artifacts of one proof must belong together: the build record, the freeze, the manifest and the
/// result carry the same build, base and policy version (before any replay is trusted).
pub fn bind_artifacts(
    open: &BuildOpen,
    freeze: &Freeze,
    manifest: &Manifest,
    result: &BuildResult,
) -> Result<(), String> {
    let same = open.build == manifest.build
        && open.build == result.build
        && open.base == manifest.base
        && freeze.base == manifest.base
        && open.policy_version == POLICY_VERSION
        && manifest.policy.version == POLICY_VERSION
        && freeze.policy_version == POLICY_VERSION;
    if same {
        Ok(())
    } else {
        Err("artifacts of different builds, bases or policies: the open record, freeze, manifest and result must match".into())
    }
}

/// The tip of main that was read must be the base the train is built on.
pub fn require_base_is_tip(tip: &str, base: &str) -> Result<(), String> {
    if tip == base {
        Ok(())
    } else {
        Err(format!(
            "stale_base: main's tip is {tip}, the train base is {base}"
        ))
    }
}

/// Builds, verifies and publishes one train. Nothing is built while main is red or pending, or when the
/// tip that was read is not the base; the build record is written before the first merge.
pub fn build_train(b: &Build, main: &State, tip: &str) -> Result<Vec<String>, String> {
    build_train_inner(b, main, tip, None, false).map(|(lines, _)| lines)
}

/// Build one fresh, complete train from the READY union of the waiting source manifests.
pub fn build_combined_train(
    b: &Build,
    main: &State,
    tip: &str,
    sources: &[Manifest],
) -> Result<Vec<String>, String> {
    build_train_inner(b, main, tip, Some(sources), false).map(|(lines, _)| lines)
}

/// Build a timer selection and publish it only if every source and new part is included.
pub(super) fn build_scheduled_train(
    b: &Build,
    main: &State,
    tip: &str,
    sources: &[Manifest],
) -> Result<Option<build::BuildResult>, String> {
    build_train_inner(b, main, tip, Some(sources), true).map(|(_, blocked)| blocked)
}

/// Run the shared builder and require complete delivery before publishing a combined train.
fn build_train_inner(
    b: &Build,
    main: &State,
    tip: &str,
    sources: Option<&[Manifest]>,
    extend: bool,
) -> Result<(Vec<String>, Option<build::BuildResult>), String> {
    require_open_main(main)
        .map_err(|word| format!("{word}: no train is built while main is not green"))?;
    require_base_is_tip(tip, &b.base)?;
    if b.open.policy_version != POLICY_VERSION || b.open.base != b.base || b.open.build != b.name {
        return Err("the build record does not match this build".into());
    }
    if let Some(sources) = sources {
        build::check_combined_parts(&b.repo, &b.base, &b.name, sources, &b.parts, extend)?;
    }
    let combined = sources.is_some();
    let accepted = super::accept::require(&b.accept, &b.parts)?;
    let mut artifacts = if combined {
        Some(super::combine::Artifacts::begin(b)?)
    } else {
        std::fs::create_dir_all(&b.out).map_err(|e| e.to_string())?;
        write(&b.out.join(format!("{}.open.json", b.name)), &b.open)?;
        None
    };
    let input = BuildInput {
        repo: &b.repo,
        build: b.name.clone(),
        base: b.base.clone(),
        parts: b.parts.clone(),
        attributes: b.attributes.clone(),
        cap: b.cap,
        resolutions: b.resolutions.clone(),
        protected: b.protected.clone(),
    };
    let mut outcome = if let Some(artifacts) = &mut artifacts {
        let outcome = if extend {
            build::build_scheduled(&input)?
        } else {
            build::build_complete(&input)?
        };
        if extend && outcome.manifest.is_none() {
            return Ok((Vec::new(), Some(outcome.result)));
        }
        artifacts.held(
            outcome
                .manifest
                .as_ref()
                .ok_or("combine: no complete manifest")?,
        );
        outcome
    } else {
        build::build(&input)?
    };
    if let Some(manifest) = &mut outcome.manifest {
        manifest.review_rules = b
            .parts
            .iter()
            .zip(&accepted)
            .filter(|(part, _)| outcome.result.merged.contains(&part.pr))
            .map(|(part, admission)| (part.pr, admission.rule.clone()))
            .collect();
    }
    // The proof comes first; the branch is published only for a train that passed it.
    if let Some(m) = &outcome.manifest {
        build::verify_manifest_with(&b.repo, m, &b.parts, &b.resolutions, &b.protected)?;
    }
    build::verify_result(&b.repo, &b.base, &outcome.result, outcome.manifest.as_ref())?;
    let warnings = if let Some(m) = &outcome.manifest {
        let warnings = build::shared_part_paths(&b.repo, m)?;
        if let Some(artifacts) = &mut artifacts {
            artifacts.publish(m, &outcome.result)?;
        } else {
            write(&b.out.join(format!("{}.manifest.json", b.name)), m)?;
            build::publish(&b.repo, &b.branch, m)?;
        }
        warnings
    } else {
        Vec::new()
    };
    if !combined {
        write(
            &b.out.join(format!("{}.result.json", b.name)),
            &outcome.result,
        )?;
    }
    let mut lines = vec![format!(
        "train {}: {} merged, {} left out",
        b.name,
        outcome.result.merged.len(),
        outcome.result.left_out.len()
    )];
    if let Some(m) = &outcome.manifest {
        lines.push(format!("branch {} head {}", b.branch, m.train_sha));
    }
    for l in &outcome.result.left_out {
        lines.push(format!("left out #{} ({}) {:?}", l.pr, l.head, l.reason));
        if let Some(part) = b.parts.iter().find(|part| part.pr == l.pr) {
            if let Some(base) = &part.own_base {
                if l.reason == super::train::Reason::Conflict {
                    let parent = part.parent.as_ref().map_or(base, |parent| &parent.head);
                    lines.push(format!("part #{} could not replay without {parent}", l.pr));
                }
            }
        }
    }
    lines.extend(warnings);
    lines.extend(
        b.parts
            .iter()
            .zip(accepted)
            .filter(|(part, _)| outcome.result.merged.contains(&part.pr))
            .map(|(_, admission)| admission.line),
    );
    Ok((lines, None))
}

#[derive(serde::Deserialize)]
pub struct ResolutionLog {
    pub writers: std::collections::BTreeMap<String, String>,
    pub log: Vec<(Append, Result<Outcome, Refusal>)>,
}

/// The adopted results of `build`, from the replay of the recorded resolution log (never caller-supplied).
pub fn adopted_from_log(path: &str, build: &str) -> Result<Vec<Adopted>, String> {
    let log: ResolutionLog = read(path)?;
    let ledger = resolve::replay(log.writers, &log.log)
        .map_err(|at| format!("resolution log refused at append {at}"))?;
    Ok(ledger.adopted(build))
}

fn write(path: &Path, value: &impl serde::Serialize) -> Result<(), String> {
    std::fs::write(
        path,
        serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())
}

pub(super) fn read<T: serde::de::DeserializeOwned>(path: &str) -> Result<T, String> {
    serde_json::from_slice(&std::fs::read(path).map_err(|e| format!("{path}: {e}"))?)
        .map_err(|e| format!("{path}: {e}"))
}

fn flag_value(args: &[String], names: &[&str]) -> String {
    args.windows(2)
        .find_map(|w| names.contains(&w[0].as_str()).then(|| w[1].clone()))
        .unwrap_or_default()
}

/// Parse paired flags for dispatch and for recording the parameters a cut uses.
fn paired_flags(cmd: &str, rest: &[String]) -> Result<BTreeMap<String, String>, String> {
    let mut flags = BTreeMap::new();
    let mut it = rest.iter();
    while let Some(k) = it.next() {
        let key = k.strip_prefix("--").ok_or(USAGE)?;
        if cmd == "alpha" && key == "accepted" {
            flags.insert(key.into(), "yes".into());
            continue;
        }
        if key == "combine" && (cmd != "build" || flags.contains_key("combine")) {
            return Err("combine: supply --combine once and only with build".into());
        }
        let duplicate = flags
            .insert(key.to_owned(), it.next().ok_or(USAGE)?.clone())
            .is_some();
        if cmd == "cut" && duplicate {
            return Err(format!("cut: duplicate --{key}"));
        }
    }
    Ok(flags)
}

pub fn run(home: &Path, args: &[String]) -> i32 {
    let python = || crate::base_fresh::python_command(None);
    let started = std::time::Instant::now();
    let result = run_inner(home, args, &python);
    if args.first().is_some_and(|cmd| cmd == "cut") {
        let flags = paired_flags("cut", &args[1..]).ok();
        crate::site::record(
            home,
            serde_json::json!({
                "command": "land-train-cut",
                "branch": flags.as_ref().and_then(|flags| flags.get("branch")),
                "base": flags.as_ref().and_then(|flags| flags.get("base")),
                "duration_ms": started.elapsed().as_millis() as u64,
                "outcome": if result.is_ok() { "ok" } else { "error" },
                "error": result.as_ref().err().and_then(|err| err.lines().next()),
            }),
        );
    }
    if let Some(cmd) = args
        .first()
        .filter(|cmd| matches!(cmd.as_str(), "go-collect" | "go-publish"))
    {
        crate::site::record(
            home,
            serde_json::json!({
                "command": format!("land-train-{cmd}"),
                "pr": flag_value(args, &["--pr"]),
                "ci_run": flag_value(args, &["--ci-run"]),
                "attempt": flag_value(args, &["--attempt"]),
                "duration_ms": started.elapsed().as_millis() as u64,
                "outcome": if result.is_ok() { "ok" } else { "error" },
                "error": result.as_ref().err().and_then(|err| err.lines().next()),
            }),
        );
    }
    if let Some(cmd) = args.first().map(String::as_str).filter(|c| {
        matches!(
            *c,
            "deploy-plan" | "deploy-apply" | "deploy-host" | "deploy-train" | "finish"
        )
    }) {
        let host = Some(flag_value(args, &["--host"]))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "train".to_owned());
        let head = flag_value(
            args,
            &[
                "--landed-head",
                "--head",
                "--merge",
                "--train-head",
                "--rev",
                "--previous-main",
                "--pr",
            ],
        );
        super::deploy_telemetry::record_and_notify(
            home,
            &format!("land-train-{cmd}"),
            cmd,
            &host,
            &head,
            started,
            &result,
            |lines| Some(lines.len()),
        );
    }
    match result {
        Ok(lines) => {
            lines.iter().for_each(|l| println!("{l}"));
            // The host install dry run exits 1 when it found something missing.
            let missing = args.first().is_some_and(|c| c == "deploy-host")
                && lines.iter().any(|l| l.starts_with("MISSING "));
            i32::from(missing)
        }
        Err(e) => {
            eprintln!("{e}");
            if e.starts_with("usage") {
                2
            } else {
                3
            }
        }
    }
}

pub(super) fn run_inner(
    home: &Path,
    args: &[String],
    python: &dyn Fn() -> Command,
) -> Result<Vec<String>, String> {
    let (cmd, rest) = args.split_first().ok_or(USAGE)?;
    if cmd == "finish" {
        // Its own flags: --apply takes no value and --deploy repeats.
        return super::finish_cli::run_cli(rest);
    }
    let flags = paired_flags(cmd, rest)?;
    let need = |k: &str| {
        flags
            .get(k)
            .cloned()
            .ok_or_else(|| format!("{USAGE}\nmissing --{k}"))
    };
    if cmd == "tick" {
        return super::tick::run(home, &flags);
    }
    if cmd == "alpha" {
        if flags.contains_key("accepted") {
            return super::tick::promote_beta(home, &flags);
        }
        return super::alpha::run(home, &flags);
    }
    if cmd == "waiting" {
        return super::waiting::report(
            home,
            Path::new(&need("repo")?),
            flags.get("accept-dir").map(Path::new),
            flags.get("single-seat").map(String::as_str),
            flags.get("format").is_some_and(|format| format == "count"),
        );
    }
    if cmd == "review-queued" {
        return super::review_retry::run(
            home,
            PathBuf::from(need("repo")?),
            need("head")?,
            Path::new(&need("accept-dir")?),
            flags.get("single-seat").map(String::as_str),
        );
    }
    if cmd == "drive" {
        return super::driver::run(home, &flags);
    }
    if cmd == "plan" {
        let trains: Vec<super::parallel::TrainState> = read(&need("trains")?)?;
        return super::parallel::plan(&need("main")?, &trains)
            .iter()
            .map(|step| serde_json::to_string(step).map_err(|error| error.to_string()))
            .collect();
    }
    if cmd == "remerge" {
        return super::remerge::run(&flags);
    }
    if cmd == "push" {
        let repo = PathBuf::from(need("repo")?);
        let branch = need("branch")?;
        super::push::run(&repo, &branch)?;
        return Ok(vec![format!("pushed {branch}")]);
    }
    if cmd == "deploy-plan" {
        return super::deploy_plan_cli::run_cli(&flags, python);
    }
    if cmd == "deploy-apply" {
        return super::deploy_apply::run_cli(&flags);
    }
    if cmd == "deploy-guard" {
        return super::deploy_guard::run_cli(home, &flags);
    }
    if cmd == "deploy-host" {
        return super::deploy_host::run_cli(&flags);
    }
    if cmd == "deploy-train" {
        return super::deploy_train::run_cli(&flags);
    }
    if cmd == "fold-docs" {
        return super::docs_fold::run(&flags);
    }
    if cmd == "require-full-stamp" {
        return super::full_stamp::run_cli(&flags);
    }
    if cmd == "go-verify" {
        return super::go_verify::run_cli(&flags);
    }
    if cmd == "keeper-schema" {
        return super::keeper_schema::run_cli(&flags, python);
    }
    if cmd == "require-migration" {
        return super::require_migration::run_cli(&flags, python);
    }
    if cmd == "merge-body" {
        return super::merge_body::run_cli(
            Path::new(&need("repo")?),
            &read(&need("manifest")?)?,
            Path::new(&need("seat-records")?),
            flags
                .get("review-runs")
                .map(|path| read(path))
                .transpose()?,
            flags.get("check").map(Path::new),
            python,
        );
    }
    match cmd.as_str() {
        "cut" => return super::cut::run_cli(&flags, python),
        "check" | "cut-check" => return super::cut_gate::run_cli(&flags, python),
        _ => {}
    }
    if cmd == "join-check" {
        return super::join_check::run_cli(&flags, python);
    }
    if cmd == "attribute-failure" {
        return super::failure_attribution::run(home, &flags);
    }
    if cmd == "joined-tree" {
        return super::join_check::tree_cli(&flags, python);
    }
    if cmd == "check-chain" {
        let repo = need("repo")?;
        let head = need("head")?;
        let heads = need("heads")?;
        if heads.is_empty() {
            return Err("train manifest missing (set PLANGRAPH_TRAIN_MANIFEST)".into());
        }
        return if let Some(branch) = flags.get("branch") {
            super::chain::check_push_to(Path::new(&repo), &head, Path::new(&heads), branch)
        } else {
            super::chain::check_push(Path::new(&repo), &head, Path::new(&heads))
        };
    }
    if cmd == "replay-prior-ci" {
        return super::prior_ci::record(
            Path::new(&need("repo")?),
            &need("branch")?,
            &need("head")?,
            python,
        );
    }
    if cmd == "replay-prior-ci-windows" {
        return super::prior_ci::windows_cli(&need("head")?, &need("checks")?, python);
    }
    let parts: Vec<PartIn> = read(&need("parts")?)?;
    let protected: Vec<String> = flags
        .get("protected")
        .map(|p| p.split(',').map(str::to_owned).collect())
        .unwrap_or_default();
    match cmd.as_str() {
        "build" => {
            let repo_dir = PathBuf::from(need("repo")?);
            let accept = super::accept::AcceptGate::configured(
                PathBuf::from(need("accept-dir")?),
                flags.get("single-seat").map(String::as_str),
            )?;
            // Main is read for the repository this checkout belongs to.
            let origin = super::git::out(&repo_dir, &["remote", "get-url", "origin"])?;
            let slug = crate::ci_watch::github::repository(&origin)?;
            let (repo, ledger) = main_gh::repo_and_ledger(home, Some(&slug), "main")?;
            let matrix = main_gh::matrix_from_toml(main_gh::MATRIX)?;
            let answer = main_gh::answer_for(repo, "main", ledger, &matrix);
            let name = need("name")?;
            let base = need("base")?;
            let adopted = match flags.get("resolution-log") {
                Some(p) => adopted_from_log(p, &name)?,
                None => vec![],
            };
            let b = Build {
                repo: repo_dir,
                base: base.clone(),
                parts,
                accept,
                attributes: flags
                    .get("attributes")
                    .map(|p| std::fs::read_to_string(p).map_err(|e| e.to_string()))
                    .transpose()?
                    .unwrap_or_default(),
                cap: flags
                    .get("cap")
                    .map(|c| c.parse().map_err(|_| "cap must be a number".to_owned()))
                    .transpose()?,
                resolutions: adopted,
                protected,
                open: BuildOpen {
                    build: name.clone(),
                    policy_version: POLICY_VERSION.into(),
                    base,
                    grant_digest: need("grant-digest")?,
                    snapshot_position: need("snapshot-position")?
                        .parse()
                        .map_err(|_| "snapshot-position must be a number".to_owned())?,
                },
                out: PathBuf::from(flags.get("out").cloned().unwrap_or_else(|| ".".into())),
                branch: flags
                    .get("branch")
                    .cloned()
                    .unwrap_or_else(|| format!("land/train-{name}")),
                name,
            };
            if let Some(path) = flags.get("combine") {
                let sources: Vec<Manifest> = read(path)?;
                build_combined_train(&b, &answer.state, &answer.tip, &sources)
            } else {
                build_train(&b, &answer.state, &answer.tip)
            }
        }
        "verify" | "review" | "admit" | "go-collect" | "go-publish" => {
            let path = need("manifest")?;
            let manifest_bytes = std::fs::read(&path).map_err(|e| format!("{path}: {e}"))?;
            let manifest: Manifest =
                serde_json::from_slice(&manifest_bytes).map_err(|e| format!("{path}: {e}"))?;
            let repo = PathBuf::from(need("repo")?);
            let open: BuildOpen = read(&need("open")?)?;
            let freeze: Freeze = read(&need("freeze")?)?;
            let result: BuildResult = read(&need("result")?)?;
            let adopted = match flags.get("resolution-log") {
                Some(p) => adopted_from_log(p, &manifest.build)?,
                None => vec![],
            };
            bind_artifacts(&open, &freeze, &manifest, &result)?;
            check_freeze(&open, &result.snapshot, &freeze)
                .map_err(|e| format!("freeze refused: {e:?}"))?;
            if freeze.selection != parts {
                return Err(
                    "freeze refused: the selection is not the one recomputed by the verifier"
                        .into(),
                );
            }
            let delta =
                build::verify_manifest_with(&repo, &manifest, &parts, &adopted, &protected)?;
            build::verify_result(&repo, &manifest.base, &result, Some(&manifest))?;
            let mut lines = vec![format!(
                "train {} matches its manifest, result and freeze",
                manifest.build
            )];
            if let Some(path) = flags.get("replay-out") {
                let bytes = serde_json::to_vec_pretty(&delta.go_replay(&manifest_bytes))
                    .map_err(|e| e.to_string())?;
                pg_worker_core::run::record_io::atomic_write_private(Path::new(path), &bytes)
                    .map_err(|e| e.to_string())?;
            }
            let collect = cmd == "go-collect";
            let verify_seat = matches!(cmd.as_str(), "admit" | "go-publish")
                || (collect && (flags.contains_key("item") || flags.contains_key("review-run")));
            let mut accepted_review = None;
            if flags.contains_key("delta-out") || cmd == "review" || verify_seat {
                let packet = super::delta::ReviewPacket::new(&delta, &repo, &manifest, python)?;
                if verify_seat {
                    let config = std::env::var_os("XDG_CONFIG_HOME")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| home.join(".config"))
                        .join("plangraph/keeper.json");
                    let run = need("review-run")?;
                    packet.require_review(&config, &need("item")?, &run, python)?;
                    if cmd == "admit" {
                        super::delta::record_admission(home, &delta.train_sha, &run)?;
                    }
                    accepted_review = Some(run);
                }
                if cmd == "review" {
                    let run_id = packet.dispatch(&repo, &need("item")?, python)?;
                    lines.push(format!("train delta review run {run_id}"));
                }
                if let Some(path) = flags.get("delta-out") {
                    let packet = serde_json::to_vec_pretty(&packet).map_err(|e| e.to_string())?;
                    pg_worker_core::run::record_io::atomic_write_private(Path::new(path), &packet)
                        .map_err(|e| e.to_string())?;
                }
            }
            if collect {
                lines.push(super::go_collect_cli::run(
                    home,
                    &repo,
                    &flags,
                    delta.go_replay(&manifest_bytes),
                    accepted_review,
                    python,
                )?);
            } else if cmd == "go-publish" {
                lines.push(super::go_publish::run(
                    home,
                    &repo,
                    &manifest,
                    &flags,
                    delta.go_replay(&manifest_bytes),
                    accepted_review,
                    python,
                )?);
            }
            Ok(lines)
        }
        _ => Err(USAGE.into()),
    }
}
