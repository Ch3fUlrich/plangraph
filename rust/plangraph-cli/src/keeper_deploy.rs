//! Switch a Keeper drop-in, prove the running deployment, and restore it on failure.
use crate::{atomic, land::keeper_schema};
use pg_worker_core::host_command;
use serde::Deserialize;
use serde_json::Value;
use std::{
    fs, io,
    path::{Component, Path, PathBuf},
    process::{Command, Output},
    time::{Duration, Instant},
};

mod registry;

pub(crate) const KEEPER: &str = "plangraph-keeper.service";
const STEP_LIMIT: Duration = Duration::from_secs(30);
// Full snapshots contain item descriptions and evidence as well as claim state.
const SNAPSHOT_STDOUT_LIMIT: usize = 64 * 1024 * 1024;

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
    fn run(&self, landed: Option<&str>) -> Result<(), String> {
        self.validate()?;
        let revision = crate::land::git::out(&self.checkout, &["rev-parse", "HEAD"])?;
        if landed.is_some_and(|landed| landed != revision) {
            return Err(
                "Keeper deployment checkout differs from the authorized landed revision".into(),
            );
        }
        let _lock = atomic::try_lock(&self.drop_in).map_err(|error| error.to_string())?;
        let saved = self.drop_in.with_extension("before-deploy");
        if saved.try_exists().map_err(|error| error.to_string())? {
            self.restore(&saved, true)?;
            return Err(
                "restored a Keeper deployment interrupted before smoke confirmation".into(),
            );
        }
        self.require_tree(&self.previous_checkout)?;
        let python = || crate::base_fresh::python_command(None);
        if keeper_schema::at(&self.previous_checkout, "HEAD", &python)?
            != keeper_schema::at(&self.checkout, &revision, &python)?
        {
            return Err("Keeper schema changed; use the protected migration restart".into());
        }
        let registry = registry::render(&self.checkout, &revision, landed.is_some())?;
        self.require_idle(&self.previous_checkout)?;
        atomic::copy(&self.drop_in, &saved).map_err(|error| error.to_string())?;
        let mut restart_attempted = false;
        let result = (|| {
            self.publish_drop_in(registry.as_deref())?;
            self.reload_checkout(&self.checkout)?;
            self.require_idle(&self.previous_checkout)?;
            restart_attempted = true;
            self.restart_services()?;
            self.smoke(Instant::now() + Duration::from_secs(60))
        })();
        match result {
            Ok(()) => fs::remove_file(saved).map_err(|error| error.to_string()),
            Err(reason) => match self.restore(&saved, restart_attempted) {
                Ok(()) => Err(format!(
                    "{reason}; restored previous Keeper checkout and drop-in"
                )),
                Err(error) => Err(format!("{reason}; Keeper rollback failed: {error}")),
            },
        }
    }

    /// Publish the candidate and its manifest-managed environment in one file replacement.
    fn publish_drop_in(&self, registry: Option<&str>) -> Result<(), String> {
        let publish = || {
            let Some(registry) = registry else {
                return atomic::copy(&self.candidate_drop_in, &self.drop_in);
            };
            atomic::regular(&self.candidate_drop_in)?;
            let mut body = fs::read(&self.candidate_drop_in)?;
            body.extend_from_slice(registry.as_bytes());
            atomic::write_keeping_permissions(&self.drop_in, &body)
        };
        publish().map_err(|error| format!("publish Keeper drop-in: {error}"))
    }

    /// Restore the previous configuration even if the candidate cannot serve requests.
    fn restore(&self, saved: &Path, restart_attempted: bool) -> Result<(), String> {
        atomic::copy(saved, &self.drop_in).map_err(|error| error.to_string())?;
        self.reload_checkout(&self.previous_checkout)?;
        if restart_attempted {
            self.restart_services()?;
        }
        fs::remove_file(saved).map_err(|error| error.to_string())
    }

    /// Reload the drop-in and verify which checkout the next start would use.
    fn reload_checkout(&self, checkout: &Path) -> Result<(), String> {
        ctl(&["daemon-reload"], "reload Keeper drop-in")?;
        self.require_tree(checkout)
    }

    /// Restart Keeper before the dependent spawner.
    fn restart_services(&self) -> Result<(), String> {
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

    /// Require an all-project live read before restarting a Keeper that serves claims.
    fn require_idle(&self, checkout: &Path) -> Result<(), String> {
        let read = |verb| {
            let mut command = Command::new(&self.client);
            command.current_dir(checkout).args([
                "keeper",
                "--as",
                &self.close_role,
                verb,
                "--json",
            ]);
            let step = format!("Keeper restart {verb}");
            let output = if verb == "snapshot" {
                host_command::capture_with_stdout_limit(
                    &mut command,
                    STEP_LIMIT,
                    SNAPSHOT_STDOUT_LIMIT,
                )
            } else {
                host_command::capture(&mut command, STEP_LIMIT)
            };
            let output = checked_output(output, &step)?;
            // The snapshot CLI reports its offline fallback on stderr.
            if !output.stderr.is_empty() {
                return Err(format!("{step}: cannot verify a live response"));
            }
            serde_json::from_slice::<Value>(&output.stdout)
                .map_err(|_| format!("{step}: invalid response"))
        };
        let identity = read("whoami")?;
        if !matches!(identity["role"].as_str(), Some("router" | "system"))
            || identity["projects"] != serde_json::json!([])
        {
            return Err("Keeper restart requires an unscoped router or system reader".into());
        }
        let snapshot = read("snapshot")?;
        if !snapshot["head_seq"].is_u64() || snapshot.get("filter").is_some() {
            return Err("Keeper restart requires a complete snapshot".into());
        }
        let items = snapshot["items"]
            .as_array()
            .ok_or("Keeper restart snapshot omitted items")?;
        let now = chrono::Utc::now();
        for item in items {
            let state = item["state"]
                .as_str()
                .ok_or("Keeper restart snapshot omitted item state")?;
            if state == "claimed"
                && item["lease_until"]
                    .as_str()
                    .and_then(|lease| chrono::DateTime::parse_from_rfc3339(lease).ok())
                    .is_none_or(|lease| lease > now)
            {
                return Err("Keeper restart held while there are live claims".into());
            }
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
    let output = checked_output(host_command::capture(command, limit), step)?;
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Capture a successful bounded operation without emitting its output.
fn checked_output(output: io::Result<Output>, step: &str) -> Result<Output, String> {
    let output = output.map_err(|error| format!("{step}: {error}"))?;
    if !output.status.success() {
        return Err(format!("{step}: {}", output.status));
    }
    Ok(output)
}

/// Load and execute a configured same-schema deployment.
pub fn run(config: &Path) -> Result<(), String> {
    load(config)?.run(None)
}

/// Deploy a Keeper checkout pinned to the revision authorized by the train.
pub(crate) fn run_landed(config: &Path, revision: &str) -> Result<(), String> {
    load(config)?.run(Some(revision))
}

/// Read deployment inputs before contacting the user manager.
fn load(config: &Path) -> Result<Deploy, String> {
    let file = fs::File::open(config)
        .map_err(|error| format!("Keeper deployment configuration: {error}"))?;
    serde_json::from_reader(file).map_err(|error| error.to_string())
}
