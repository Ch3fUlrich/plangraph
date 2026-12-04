use pg_worker_core::git_test_support::command;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

const REGISTRY: &str = include_str!("../../../docs/schemas/examples/hosts.example.json");

struct Fixture {
    root: tempfile::TempDir,
    head: String,
    tree: String,
}

impl Fixture {
    fn new() -> Self {
        Self::with_suites(&["python", "rust"])
    }

    fn with_suites(required_suites: &[&str]) -> Self {
        let root = tempfile::tempdir().unwrap();
        git(root.path(), &["init", "-qb", "fixture"]);
        fs::write(root.path().join("fixture"), "candidate").unwrap();
        write_policy(root.path(), required_suites);
        git(root.path(), &["add", "."]);
        git(root.path(), &["commit", "-qm", "fixture"]);
        let head = git(root.path(), &["rev-parse", "HEAD"]);
        let tree = git(root.path(), &["rev-parse", "HEAD^{tree}"]);
        fs::write(root.path().join("hosts.json"), REGISTRY).unwrap();
        Self { root, head, tree }
    }

    fn receipt(&self) -> Value {
        json!({
            "kind": "full", "version": 1, "source": "registered_host",
            "head": self.head, "tree": self.tree, "host": "code",
            "run_id": "run-fixture", "job_id": "job-fixture", "exit": 0, "finished_at": 1,
            "required_suites": ["python", "rust"],
            "suites": [{"id": "python", "cases": 3, "exit": 0},
                       {"id": "rust", "cases": 2, "exit": 0}]
        })
    }

    fn cli(&self, action: &str, digest: &str) -> Output {
        self.cli_for_host(action, digest, "code")
    }

    fn cli_for_host(&self, action: &str, digest: &str, host: &str) -> Output {
        self.command(action, digest, host).output().unwrap()
    }

    fn command(&self, action: &str, digest: &str, host: &str) -> Command {
        let mut cli = Command::new(env!("CARGO_BIN_EXE_plangraph"));
        pg_worker_core::git_test_support::configure(&mut cli, self.root.path());
        cli.env("PG_LANDING_HOSTS", self.root.path().join("hosts.json"));
        cli.args([
            "fast-checks",
            action,
            "--repo",
            "plangraph",
            "--head",
            &self.head,
            "--host",
            host,
            "--run-id",
            "run-fixture",
            "--job-id",
            "job-fixture",
            "--sha256",
            digest,
        ]);
        if action == "--record-full" {
            cli.args(["--receipt", "worker-report.json"]);
        }
        cli
    }

    fn stamp(&self) -> std::path::PathBuf {
        self.root
            .path()
            .join(".git/plangraph-state/fast-checks")
            .join(format!("{}.full.json", self.head))
    }

    fn report(&self, receipt: &Value) -> (Vec<u8>, String) {
        let bytes = serde_json::to_vec(receipt).unwrap();
        fs::write(self.root.path().join("worker-report.json"), &bytes).unwrap();
        let digest = format!("{:x}", Sha256::digest(&bytes));
        (bytes, digest)
    }
}

fn write_policy(root: &Path, required_suites: &[&str]) {
    let path = root.join(pg_worker_core::fast_check_stamp::full::POLICY_PATH);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(
        path,
        json!({"required_suites": required_suites}).to_string(),
    )
    .unwrap();
}

fn git(root: &Path, args: &[&str]) -> String {
    let output = command(root).args(args).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap().trim().into()
}

#[test]
fn full_host_stamp_records_and_verifies_exact_trusted_receipt() {
    let fixture = Fixture::new();
    let (bytes, digest) = fixture.report(&fixture.receipt());
    assert!(!fixture.cli("--verify-full", &digest).status.success());
    let published = fixture.cli("--record-full", &digest);
    assert!(published.status.success(), "{published:?}");
    assert_eq!(fs::read(fixture.stamp()).unwrap(), bytes);
    let verified = fixture.cli("--verify-full", &digest);
    assert!(verified.status.success(), "{verified:?}");
    let report: Value = serde_json::from_slice(&verified.stdout).unwrap();
    assert_eq!(report["head"], fixture.head);
    assert_eq!(report["tree"], fixture.tree);
    assert_eq!(report["run_id"], "run-fixture");
    assert_eq!(report["job_id"], "job-fixture");
    assert!(!fixture
        .cli("--verify-full", &"0".repeat(64))
        .status
        .success());
    let mut tampered = bytes;
    tampered.push(b'\n');
    fs::write(fixture.stamp(), tampered).unwrap();
    assert!(!fixture.cli("--verify-full", &digest).status.success());
}

#[test]
fn full_host_stamp_refuses_wrong_source_or_failed_and_incomplete_runs() {
    let fixture = Fixture::new();
    for (field, value, diagnostic) in [
        ("/head", json!("0".repeat(40)), "head/tree"),
        ("/tree", json!("0".repeat(40)), "head/tree"),
        ("/host", json!("unknown-host"), "host/run/job"),
        ("/run_id", json!("different-run"), "host/run/job"),
        ("/job_id", json!("different-job"), "host/run/job"),
        ("/source", json!("hosted_ci"), "registered_host"),
        ("/kind", json!("affected"), "full"),
        ("/version", json!(2), "unsupported"),
        ("/required_suites", json!(["python"]), "required suites"),
        ("/suites", json!([]), "suite evidence"),
        ("/suites/0/cases", json!(0), "zero cases"),
        ("/suites/0/exit", json!(1), "exit 1"),
        ("/exit", json!(1), "exit 1"),
        ("/finished_at", json!(0), "finished_at"),
    ] {
        let mut receipt = fixture.receipt();
        *receipt.pointer_mut(field).unwrap() = value;
        let (_, digest) = fixture.report(&receipt);
        let refused = fixture.cli("--record-full", &digest);
        assert!(!refused.status.success(), "{field}: {refused:?}");
        assert!(
            String::from_utf8_lossy(&refused.stderr).contains(diagnostic),
            "{field}: {refused:?}"
        );
        assert!(!fixture.stamp().exists(), "{field}");
    }
    let mut expired = fixture.receipt();
    expired["expires_at"] = json!(2);
    let (_, digest) = fixture.report(&expired);
    let refused = fixture.cli("--record-full", &digest);
    assert!(!refused.status.success(), "{refused:?}");
    assert!(String::from_utf8_lossy(&refused.stderr).contains("expires_at"));
}

#[test]
fn full_host_stamp_refuses_unregistered_host_with_matching_run_pins() {
    let fixture = Fixture::new();
    let mut receipt = fixture.receipt();
    receipt["host"] = json!("unknown-host");
    let (_, digest) = fixture.report(&receipt);
    let refused = fixture.cli_for_host("--record-full", &digest, "unknown-host");
    assert!(!refused.status.success(), "{refused:?}");
    assert!(String::from_utf8_lossy(&refused.stderr).contains("not registered"));
    assert!(!fixture.stamp().exists());
}

#[test]
fn forged_receipt_with_narrow_suites_is_refused_by_the_tracked_policy() {
    let fixture = Fixture::new();
    let (_, digest) = fixture.report(&python_only_receipt(&fixture));
    let refused = fixture.cli("--record-full", &digest);
    assert!(!refused.status.success(), "{refused:?}");
    assert!(String::from_utf8_lossy(&refused.stderr).contains("tracked suite policy"));
    assert!(!fixture.stamp().exists());
    let refused = fixture
        .command("--record-full", &digest, "code")
        .args(["--required-suites", "python"])
        .output()
        .unwrap();
    assert!(!refused.status.success());
    assert_eq!(
        String::from_utf8_lossy(&refused.stderr).trim(),
        "fast-checks: unexpected argument --required-suites"
    );
    assert!(!fixture.stamp().exists());
}

fn python_only_receipt(fixture: &Fixture) -> Value {
    let mut receipt = fixture.receipt();
    receipt["required_suites"] = json!(["python"]);
    receipt["suites"] = json!([{"id": "python", "cases": 1, "exit": 0}]);
    receipt
}

#[test]
fn full_host_stamp_uses_the_policy_committed_in_the_fixture() {
    let fixture = Fixture::with_suites(&["python"]);
    let (_, digest) = fixture.report(&python_only_receipt(&fixture));
    let published = fixture.cli("--record-full", &digest);
    assert!(published.status.success(), "{published:?}");
    let verified = fixture.cli("--verify-full", &digest);
    assert!(verified.status.success(), "{verified:?}");
}

#[test]
fn full_host_stamp_ignores_replacement_policy() {
    let fixture = Fixture::new();
    let root = fixture.root.path();
    write_policy(root, &["python"]);
    git(root, &["commit", "-qam", "different policy"]);
    let replacement = git(root, &["rev-parse", "HEAD"]);
    git(root, &["replace", &fixture.head, &replacement]);

    let (_, digest) = fixture.report(&python_only_receipt(&fixture));
    let refused = fixture.cli("--record-full", &digest);
    assert!(!refused.status.success(), "{refused:?}");
    assert!(String::from_utf8_lossy(&refused.stderr).contains("tracked suite policy"));
    assert!(!fixture.stamp().exists());

    let (_, digest) = fixture.report(&fixture.receipt());
    let published = fixture.cli("--record-full", &digest);
    assert!(published.status.success(), "{published:?}");
    let verified = fixture.cli("--verify-full", &digest);
    assert!(verified.status.success(), "{verified:?}");
}

#[test]
fn land_train_requires_the_full_stamp_for_the_head() {
    let fixture = Fixture::new();
    let (_, digest) = fixture.report(&fixture.receipt());
    let land = |digest: &str| {
        let mut cli = Command::new(env!("CARGO_BIN_EXE_plangraph"));
        pg_worker_core::git_test_support::configure(&mut cli, fixture.root.path());
        cli.env("PG_LANDING_HOSTS", fixture.root.path().join("hosts.json"));
        cli.args([
            "land-train",
            "require-full-stamp",
            "--repo",
            ".",
            "--repo-id",
            "plangraph",
            "--head",
            &fixture.head,
            "--host",
            "code",
            "--run-id",
            "run-fixture",
            "--job-id",
            "job-fixture",
            "--sha256",
            digest,
        ]);
        cli.output().unwrap()
    };
    assert!(!land(&digest).status.success(), "no stamp yet");
    assert!(fixture.cli("--record-full", &digest).status.success());
    let landed = land(&digest);
    assert!(landed.status.success(), "{landed:?}");
    assert!(!land(&"0".repeat(64)).status.success());
}
