//! Switch a Keeper drop-in, prove the running deployment, and restore it on failure.
use crate::{atomic, land::keeper_schema};
use pg_worker_core::host_command;
use serde::Deserialize;
use std::{
    fs,
    path::{Component, Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

pub(crate) const KEEPER: &str = "plangraph-keeper.service";
const STEP_LIMIT: Duration = Duration::from_secs(30);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Deploy {
    previous_checkout: PathBuf,
    checkout: PathBuf,
    drop_in: PathBuf,
    candidate_drop_in: PathBuf,
    spawner_service: String,
    client: PathBuf,
    claim_role: String,
    probe_item: String,
    close_role: String,
    close_item: String,
    decision: String,
    decisions_repo: Option<PathBuf>,
    decisions_path: PathBuf,
}

impl Deploy {
    /// Require exact file locations and a relative origin decisions document.
    fn validate(&self) -> Result<(), String> {
        if [
            &self.previous_checkout,
            &self.checkout,
            &self.drop_in,
            &self.candidate_drop_in,
            &self.client,
        ]
        .iter()
        .any(|path| !path.is_absolute())
            || self
                .decisions_repo
                .as_ref()
                .is_some_and(|path| !path.is_absolute())
            || self.decisions_path.as_os_str().is_empty()
            || !self
                .decisions_path
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
        {
            return Err("invalid Keeper deployment paths".into());
        }
        let plain = |word: &str| {
            !word.is_empty()
                && !word.starts_with('-')
                && word
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
        };
        if !self.spawner_service.ends_with(".service")
            || self.spawner_service == KEEPER
            || [
                &self.spawner_service,
                &self.claim_role,
                &self.probe_item,
                &self.close_role,
                &self.close_item,
                &self.decision,
            ]
            .iter()
            .any(|word| !plain(word))
            || self.probe_item == self.close_item
        {
            return Err("invalid Keeper deployment probe or unit".into());
        }
        Ok(())
    }

    /// Keep a durable previous drop-in until the post-restart probes have passed.
    fn run(&self) -> Result<(), String> {
        self.validate()?;
        let _lock = atomic::try_lock(&self.drop_in).map_err(|error| error.to_string())?;
        let saved = self.drop_in.with_extension("before-deploy");
        if saved.try_exists().map_err(|error| error.to_string())? {
            self.restore(&saved)?;
            return Err(
                "restored a Keeper deployment interrupted before smoke confirmation".into(),
            );
        }
        self.require_tree(&self.previous_checkout)?;
        let python = || crate::base_fresh::python_command(None);
        let schema = |repo| keeper_schema::at(repo, "HEAD", &python);
        if schema(&self.previous_checkout)? != schema(&self.checkout)? {
            return Err("Keeper schema changed; use the protected migration restart".into());
        }
        atomic::copy(&self.drop_in, &saved).map_err(|error| error.to_string())?;
        let activate = || {
            atomic::copy(&self.candidate_drop_in, &self.drop_in)
                .map_err(|error| format!("publish Keeper drop-in: {error}"))?;
            self.restart(&self.checkout)?;
            self.smoke(Instant::now() + Duration::from_secs(60))
        };
        match activate() {
            Ok(()) => fs::remove_file(saved).map_err(|error| error.to_string()),
            Err(reason) => match self.restore(&saved) {
                Ok(()) => Err(format!(
                    "{reason}; restored previous Keeper checkout and drop-in"
                )),
                Err(error) => Err(format!("{reason}; Keeper rollback failed: {error}")),
            },
        }
    }

    /// Restore the previous drop-in and verify both services restarted against it.
    fn restore(&self, saved: &Path) -> Result<(), String> {
        atomic::copy(saved, &self.drop_in).map_err(|error| error.to_string())?;
        self.restart(&self.previous_checkout)?;
        fs::remove_file(saved).map_err(|error| error.to_string())
    }

    /// Reload the drop-in and restart Keeper before the dependent spawner.
    fn restart(&self, checkout: &Path) -> Result<(), String> {
        ctl(&["daemon-reload"], "reload Keeper drop-in")?;
        self.require_tree(checkout)?;
        ctl(&["restart", KEEPER], "restart Keeper")?;
        ctl(&["restart", &self.spawner_service], "restart spawner")
    }

    /// Read the effective service directory from the user manager.
    fn require_tree(&self, checkout: &Path) -> Result<(), String> {
        let directory = checked(
            Command::new("systemctl").args([
                "--user",
                "show",
                "-p",
                "WorkingDirectory",
                "--value",
                KEEPER,
            ]),
            STEP_LIMIT,
            "read Keeper working directory",
        )?;
        let expected = checkout.canonicalize().map_err(|error| error.to_string())?;
        if Path::new(directory.trim()).canonicalize().ok().as_ref() != Some(&expected) {
            return Err("Keeper unit does not name the expected deployment checkout".into());
        }
        Ok(())
    }

    /// Exercise a real claim/release, the origin decisions source, and the dry-run Keeper route.
    fn smoke(&self, deadline: Instant) -> Result<(), String> {
        let client = |role: &str| {
            let mut command = Command::new(&self.client);
            command
                .current_dir(&self.checkout)
                .args(["keeper", "--as", role]);
            command
        };
        let probe = |command: &mut Command, step| {
            checked(
                command,
                deadline.saturating_duration_since(Instant::now()),
                step,
            )
        };
        probe(
            client(&self.claim_role).args(["claim", &self.probe_item, "--lease", "2m"]),
            "claim probe",
        )?;
        probe(
            client(&self.claim_role).args(["release", &self.probe_item]),
            "release probe",
        )?;
        let repo = self.decisions_repo.as_deref().unwrap_or(&self.checkout);
        probe(
            Command::new("git").current_dir(repo).args([
                "fetch",
                "--no-tags",
                "origin",
                "+refs/heads/main:refs/remotes/origin/main",
            ]),
            "fetch origin decisions",
        )?;
        let origin = format!("refs/remotes/origin/main:{}", self.decisions_path.display());
        let decisions = probe(
            Command::new("git")
                .current_dir(repo)
                .args(["cat-file", "blob", &origin]),
            "read origin decisions",
        )?;
        if decisions.trim().is_empty() {
            return Err("read origin decisions: empty document".into());
        }
        probe(
            client(&self.close_role).args([
                "close-merged",
                &self.close_item,
                &self.decision,
                "--from-open",
            ]),
            "close_merged dry-run probe",
        )?;
        println!("KEEPER DEPLOY SMOKE ok");
        Ok(())
    }
}

/// Run a bounded systemd user-manager operation.
fn ctl(args: &[&str], step: &str) -> Result<(), String> {
    checked(
        Command::new("systemctl").arg("--user").args(args),
        STEP_LIMIT,
        step,
    )
    .map(|_| ())
}

/// Keep service or client output private while retaining the failed operation and exit status.
fn checked(command: &mut Command, limit: Duration, step: &str) -> Result<String, String> {
    if limit.is_zero() {
        return Err(format!("{step}: smoke deadline expired"));
    }
    let output =
        host_command::capture(command, limit).map_err(|error| format!("{step}: {error}"))?;
    if !output.status.success() {
        return Err(format!("{step}: {}", output.status));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Load and execute a configured same-schema deployment.
pub fn run(config: &Path) -> Result<(), String> {
    load(config)?.run()
}

/// Deploy a Keeper checkout pinned to the revision authorized by the train.
pub(crate) fn run_landed(config: &Path, revision: &str) -> Result<(), String> {
    let deploy = load(config)?;
    deploy.validate()?;
    let head = crate::land::git::out(&deploy.checkout, &["rev-parse", "HEAD"])?;
    if head != revision {
        return Err(
            "Keeper deployment checkout differs from the authorized landed revision".into(),
        );
    }
    deploy.run()
}

/// Read deployment inputs before contacting the user manager.
fn load(config: &Path) -> Result<Deploy, String> {
    let file = fs::File::open(config)
        .map_err(|error| format!("Keeper deployment configuration: {error}"))?;
    serde_json::from_reader(file).map_err(|error| error.to_string())
}
