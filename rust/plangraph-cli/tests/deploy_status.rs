use plangraph_cli::deploy_manifest::{
    fleet_view::{fleet_view, Candidate, Classification},
    ledger::{Ledger, Pins},
};
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

struct Fixture {
    root: tempfile::TempDir,
    repo: PathBuf,
    registry: PathBuf,
    state: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("repo");
        let config = root.path().join(".config/plangraph");
        let state = root.path().join(".local/state/plangraph");
        std::fs::create_dir_all(repo.join("rust/sample")).unwrap();
        std::fs::create_dir_all(repo.join("deploy")).unwrap();
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(
            repo.join("rust/sample/Cargo.toml"),
            "[package]\nname='sample'\n[package.metadata.plangraph]\nhost-binaries=['sample']\n",
        )
        .unwrap();
        std::fs::write(
            repo.join("deploy/manifest.toml"),
            "[[binary]]\npackage='sample'\nbin='sample'\nhosts=['all']\nfirst_run='sample'\n",
        )
        .unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["add", "."]);
        git(
            &repo,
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
        let mut registry: Value = serde_json::from_str(include_str!(
            "../../../docs/schemas/examples/hosts.example.json"
        ))
        .unwrap();
        registry["hosts"].as_array_mut().unwrap().truncate(1);
        registry["hosts"][0]["repos"]["plangraph"]["root"] = json!(repo);
        registry["hosts"][0]["repos"]["plangraph"]["remote"] =
            json!("https://github.com/fleet/plangraph.git");
        let path = config.join("hosts.json");
        std::fs::write(&path, registry.to_string()).unwrap();
        Self {
            root,
            repo,
            registry: path,
            state,
        }
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_plangraph"));
        command
            .env_clear()
            .env("HOME", self.root.path())
            .env("USERPROFILE", self.root.path())
            .env("XDG_CONFIG_HOME", self.root.path().join(".config"))
            .env("XDG_STATE_HOME", self.root.path().join(".local/state"))
            .env("PATH", std::env::var_os("PATH").unwrap_or_default());
        command
    }

    fn ledger_path(&self) -> PathBuf {
        self.state.join("deploy-ledgers/code.json")
    }

    fn candidate(&self) -> Ledger {
        serde_json::from_value(json!({
            "schema":1, "host":"code", "written_at":chrono::Utc::now().timestamp(),
            "pins":Pins::from_repo(&self.repo).unwrap(),
            "rows":[{"key":"binary:sample/sample","state":"live","reason":""}],
        }))
        .unwrap()
    }

    fn save(&self, ledger: &Ledger) {
        let path = self.ledger_path();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, serde_json::to_vec(ledger).unwrap()).unwrap();
    }

    fn digest(&self) -> String {
        let output = self
            .command()
            .arg("resume-digest")
            .arg(self.root.path())
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    }
}

fn git(repo: &Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn status_full_writes_current_pins() {
    let fixture = Fixture::new();
    let run = || {
        let output = fixture.command().arg("deploy-status").output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let bytes = std::fs::read(fixture.ledger_path()).unwrap();
        serde_json::from_slice::<Ledger>(&bytes).unwrap()
    };
    let mut ledger = run();
    assert_eq!(ledger.pins, Some(Pins::from_repo(&fixture.repo).unwrap()));
    assert_eq!(ledger.host, "code");
    assert_eq!(ledger.rows.len(), 1);
    ledger.rows[0].not_live_since = Some(ledger.rows[0].not_live_since.unwrap() - 42);
    fixture.save(&ledger);
    assert_eq!(run().rows[0].not_live_since, ledger.rows[0].not_live_since);

    std::fs::remove_file(fixture.repo.join("deploy/manifest.toml")).unwrap();
    let unknown = run();
    assert_eq!(unknown.pins, None);
    assert!(unknown.reason.unwrap().contains("manifest.toml"));
}

/// A sampling failure does not give an overdue deployment a new grace period.
#[test]
fn an_unreadable_sample_preserves_the_landing_deadline() {
    let fixture = Fixture::new();
    let run = || {
        let output = fixture
            .command()
            .args(["deploy-status", "--json"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice::<Ledger>(&output.stdout).unwrap()
    };
    let mut first = run();
    let since = first.written_at - 90_000;
    first.rows[0].not_live_since = Some(since);
    fixture.save(&first);

    let manifest = fixture.repo.join("deploy/manifest.toml");
    let content = std::fs::read(&manifest).unwrap();
    std::fs::remove_file(&manifest).unwrap();
    for _ in 0..2 {
        let missing = run();
        assert!(missing.pins.is_none());
        assert!(missing.reason.is_some());
    }
    std::fs::write(manifest, content).unwrap();

    assert_eq!(run().rows[0].not_live_since, Some(since));
    let status = fixture.command().arg("deploy-status").output().unwrap();
    assert!(status.status.success(), "{status:?}");
    let status = String::from_utf8(status.stdout).unwrap();
    let age = status
        .lines()
        .find(|line| line.starts_with("binary:sample/sample "))
        .and_then(|line| line.rsplit_once(" (not live for "))
        .and_then(|(_, age)| age.strip_suffix("s)"))
        .and_then(|age| age.parse::<i64>().ok());
    assert!(age.is_some_and(|age| age >= 90_000), "{status}");

    let output = fixture
        .command()
        .args(["land-train", "deploy-guard", "--repo"])
        .arg(&fixture.repo)
        .output()
        .unwrap();
    assert!(!output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("deploy_not_live"),
        "{output:?}"
    );
}

#[test]
fn fleet_check_prints_the_ledger_it_writes_as_one_json_line() {
    let fixture = Fixture::new();
    let output = fixture
        .command()
        .args(["deploy-status", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
    let printed: Ledger = serde_json::from_str(&stdout).unwrap();
    let written: Ledger =
        serde_json::from_slice(&std::fs::read(fixture.ledger_path()).unwrap()).unwrap();
    assert_eq!(printed, written);
    assert_eq!(printed.pins, Some(Pins::from_repo(&fixture.repo).unwrap()));
    let refused = fixture
        .command()
        .args(["deploy-status", "--yaml"])
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(2));
}

#[test]
fn fleet_view_prefers_exact_id_then_time_then_name() {
    let fixture = Fixture::new();
    let registry = pg_worker_core::hosts::HostRegistry::load(&fixture.registry).unwrap();
    let mut exact = fixture.candidate();
    let now = exact.written_at;
    let mut alias = exact.clone();
    alias.host = "devbox".into();
    exact.written_at -= 1;
    let mut older_alias = alias.clone();
    older_alias.written_at -= 1;
    let mut unrelated = exact.clone();
    unrelated.host = "unregistered".into();
    let candidates = [
        Candidate {
            name: "z",
            ledger: &alias,
        },
        Candidate {
            name: "a",
            ledger: &alias,
        },
        Candidate {
            name: "older",
            ledger: &older_alias,
        },
        Candidate {
            name: "unregistered",
            ledger: &unrelated,
        },
        Candidate {
            name: "exact",
            ledger: &exact,
        },
    ];
    let classify = |candidates: &[Candidate<'_>]| {
        let view = fleet_view(
            &registry,
            "plangraph",
            exact.pins.as_ref().unwrap(),
            now,
            candidates,
        )
        .unwrap();
        assert_eq!(view.hosts.len(), 1);
        assert_eq!(view.hosts[0].class, Classification::Counted);
        view.hosts[0].candidate.unwrap().to_owned()
    };
    assert_eq!(classify(&candidates), "exact");
    assert_eq!(classify(&candidates[..4]), "a");
    let mut shuffled = candidates;
    shuffled.reverse();
    assert_eq!(classify(&shuffled), "exact");
    let mut legacy = exact.clone();
    legacy.pins = None;
    let view = fleet_view(
        &registry,
        "plangraph",
        exact.pins.as_ref().unwrap(),
        now,
        &[Candidate {
            name: "legacy",
            ledger: &legacy,
        }],
    )
    .unwrap();
    assert_eq!(view.hosts[0].class, Classification::Outdated);
}

#[test]
fn digest_fails_closed_on_missing_registry_or_wrong_pins() {
    let fixture = Fixture::new();
    assert!(fixture.digest().contains("deploy-not-live unknown"));
    let mut ledger = fixture.candidate();
    fixture.save(&ledger);
    assert!(fixture.digest().contains("deploy-not-live 0"));
    ledger.written_at += 3_600;
    fixture.save(&ledger);
    assert!(fixture.digest().contains("deploy-not-live unknown"));
    ledger.written_at -= 7_201;
    fixture.save(&ledger);
    assert!(fixture.digest().contains("deploy-not-live unknown"));
    ledger.written_at = chrono::Utc::now().timestamp();
    ledger.pins.as_mut().unwrap().release_stamp = "a".repeat(64);
    fixture.save(&ledger);
    assert!(fixture.digest().contains("deploy-not-live unknown"));
    std::fs::write(&fixture.registry, "{").unwrap();
    assert!(fixture.digest().contains("deploy-not-live unknown"));
    std::fs::remove_file(&fixture.registry).unwrap();
    assert!(fixture.digest().contains("deploy-not-live unknown"));
}

#[test]
fn daily_report_displays_counted_fleet_status() {
    let fixture = Fixture::new();
    let report = || {
        let mut child = fixture
            .command()
            .args([
                "landing",
                "report",
                "fleet/plangraph",
                "--day",
                "2026-01-01",
                "--fixture",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(br#"{"stages":[]}"#)
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let mut ledger = fixture.candidate();
    fixture.save(&ledger);
    assert_eq!(report()["deploy_not_live"], 0);
    ledger.pins.as_mut().unwrap().manifest_sha256 = "a".repeat(64);
    fixture.save(&ledger);
    assert!(report()["deploy_not_live"].is_null());
}
