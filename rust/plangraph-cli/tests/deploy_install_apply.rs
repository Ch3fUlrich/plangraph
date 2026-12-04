use plangraph_cli::deploy_manifest::{
    install::{run, ApplicationState, InstallPlan, InstallRun, InstallRunner, PendingPhase},
    ledger::Pins,
    Scope,
};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, UNIX_EPOCH};

const SOURCE: &str = "example.service";
const CONTENT: &[u8] = b"[Service]\nExecStart=/bin/true\n";

struct Fixture {
    _root: tempfile::TempDir,
    repo: PathBuf,
    state: PathBuf,
    runner: FakeRunner,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("repo");
        fs::create_dir_all(repo.join("deploy/systemd")).unwrap();
        fs::create_dir_all(repo.join("rust")).unwrap();
        fs::write(repo.join("rust/source.rs"), "// fixture\n").unwrap();
        fs::write(
            repo.join("deploy/manifest.toml"),
            "[[unit]]\nname='example'\nfiles=['example.service']\nhosts=['all']\nfirst_run='sample'\n",
        )
        .unwrap();
        fs::write(repo.join("deploy/systemd").join(SOURCE), CONTENT).unwrap();
        git(&repo, &["init", "-q"]);
        commit(&repo);
        let state = root.path().join("state/application.json");
        let runner = FakeRunner {
            installed: root.path().join("units"),
            calls: Vec::new(),
            fail_restart: true,
        };
        Self {
            _root: root,
            repo,
            state,
            runner,
        }
    }

    fn run(&mut self, option: &str) -> InstallRun {
        run(
            &self.repo,
            &self.state,
            "fixture-host",
            "example",
            &[option],
            &mut self.runner,
        )
    }

    fn state(&self) -> ApplicationState {
        serde_json::from_slice(&fs::read(&self.state).unwrap()).unwrap()
    }
}

struct FakeRunner {
    installed: PathBuf,
    calls: Vec<&'static str>,
    fail_restart: bool,
}

impl InstallRunner for FakeRunner {
    fn install(&mut self, plan: &InstallPlan) -> Result<(), String> {
        self.calls.push("install");
        fs::create_dir_all(&self.installed).unwrap();
        for (name, content) in &plan.sources {
            fs::write(self.installed.join(name), content).unwrap();
        }
        Ok(())
    }

    fn installed_hashes(&self, plan: &InstallPlan) -> Result<BTreeMap<String, String>, String> {
        plan.sources
            .keys()
            .map(|name| {
                fs::read(self.installed.join(name))
                    .map(|bytes| (name.clone(), digest(&bytes)))
                    .map_err(|error| error.to_string())
            })
            .collect()
    }

    fn restart(&mut self, plan: &InstallPlan) -> Result<String, String> {
        self.calls.push("restart");
        assert_eq!(plan.target.scope, Scope::User);
        assert_eq!(plan.target.unit, SOURCE);
        if std::mem::take(&mut self.fail_restart) {
            return Err("fixture restart failed".into());
        }
        Ok("fixture-invocation".into())
    }
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn commit(repo: &Path) {
    git(repo, &["add", "."]);
    git(
        repo,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            "fixture",
        ],
    );
}

#[test]
fn failed_restart_is_nonzero_and_next_apply_recovers_with_pinned_proof() {
    let mut fixture = Fixture::new();
    // An installed revision comes from committed bytes. Local deployment edits survive the apply.
    let source = fixture.repo.join("deploy/systemd").join(SOURCE);
    fs::write(&source, b"local edit\n").unwrap();
    let failed = fixture.run("--apply");
    assert_ne!(failed.exit_code(), 0);
    assert!(format!("{failed:?}").contains("fixture restart failed"));
    let state = fixture.state();
    let pending = state.pending.unwrap();
    assert_eq!(
        pending.phase,
        PendingPhase::Restarting {
            installed: BTreeMap::from([(SOURCE.into(), digest(CONTENT))])
        }
    );
    assert_eq!(
        pending.last_error.as_deref(),
        Some("fixture restart failed")
    );
    assert_eq!(pending.target.pins, Pins::from_repo(&fixture.repo).unwrap());
    assert_eq!(
        pending.target.head,
        git(&fixture.repo, &["rev-parse", "HEAD"])
    );
    assert!(state.applied.is_none());
    assert_eq!(
        fs::read(fixture.runner.installed.join(SOURCE)).unwrap(),
        CONTENT
    );

    assert_eq!(fixture.run("--apply").exit_code(), 0);
    assert_eq!(fixture.runner.calls, ["install", "restart", "restart"]);
    let state = fixture.state();
    assert!(state.pending.is_none());
    let ledger = state.applied.unwrap();
    assert_eq!(ledger.target, pending.target);
    assert_eq!(ledger.target.host, "fixture-host");
    assert_eq!(ledger.target.family, "example");
    assert_eq!(ledger.target.unit, SOURCE);
    assert_eq!(
        ledger.proof.sources,
        BTreeMap::from([(SOURCE.into(), digest(CONTENT))])
    );
    assert_eq!(ledger.proof.sources, ledger.proof.installed);
    assert_eq!(ledger.proof.invocation, "fixture-invocation");
    assert!(ledger.applied_at > 0);
    assert_eq!(fs::read(&source).unwrap(), b"local edit\n");
}

#[test]
fn check_creates_no_state_and_preserves_pending_bytes() {
    let mut fixture = Fixture::new();
    assert_eq!(fixture.run("--invalid").exit_code(), 2);
    assert!(matches!(
        fixture.run("--check"),
        InstallRun::Checked { pending: None, .. }
    ));
    assert!(!fixture.state.parent().unwrap().exists());
    assert!(!fixture.runner.installed.exists());
    assert!(fixture.runner.calls.is_empty());

    assert_ne!(fixture.run("--apply").exit_code(), 0);
    let before = fs::read(&fixture.state).unwrap();
    let sentinel = UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    fs::File::options()
        .write(true)
        .open(&fixture.state)
        .unwrap()
        .set_modified(sentinel)
        .unwrap();
    assert!(matches!(
        fixture.run("--check"),
        InstallRun::Checked {
            pending: Some(_),
            ..
        }
    ));
    assert_eq!(fs::read(&fixture.state).unwrap(), before);
    assert_eq!(
        fs::metadata(&fixture.state).unwrap().modified().unwrap(),
        sentinel
    );
    assert_eq!(fixture.runner.calls, ["install", "restart"]);
}

#[test]
fn retry_refuses_a_different_host_or_checkout() {
    let mut fixture = Fixture::new();
    assert_ne!(fixture.run("--apply").exit_code(), 0);
    let before = fs::read(&fixture.state).unwrap();
    let wrong_host = run(
        &fixture.repo,
        &fixture.state,
        "other-fixture",
        "example",
        &["--apply"],
        &mut fixture.runner,
    );
    assert_ne!(wrong_host.exit_code(), 0);
    assert_eq!(fs::read(&fixture.state).unwrap(), before);
    assert_eq!(fixture.runner.calls, ["install", "restart"]);

    fs::write(fixture.repo.join("rust/source.rs"), "// changed fixture\n").unwrap();
    commit(&fixture.repo);
    let wrong_checkout = fixture.run("--apply");
    assert_eq!(wrong_checkout.exit_code(), 1);
    assert!(format!("{wrong_checkout:?}").contains("pins checkout"));
    assert_eq!(fs::read(&fixture.state).unwrap(), before);
    assert_eq!(fixture.runner.calls, ["install", "restart"]);
}

#[test]
fn retry_reinstalls_a_drifted_output() {
    let mut fixture = Fixture::new();
    assert_eq!(fixture.run("--apply").exit_code(), 1);
    let installed = fixture.runner.installed.join(SOURCE);
    fs::write(&installed, b"drifted\n").unwrap();
    assert_eq!(fixture.run("--apply").exit_code(), 0);
    assert_eq!(
        fixture.runner.calls,
        ["install", "restart", "install", "restart"]
    );
    assert_eq!(fs::read(installed).unwrap(), CONTENT);
}

#[test]
fn a_failing_apply_keeps_the_previous_ledger() {
    let mut fixture = Fixture::new();
    fixture.runner.fail_restart = false;
    assert_eq!(fixture.run("--apply").exit_code(), 0);
    let ledger = fixture.state().applied.unwrap();

    fixture.runner.fail_restart = true;
    assert_eq!(fixture.run("--apply").exit_code(), 1);
    let state = fixture.state();
    assert_eq!(state.applied, Some(ledger));
    assert!(state.pending.is_some());
}
