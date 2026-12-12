use super::deploy::{derive_landed, plan_with_roles, NoProbe, RoleHosts};
use super::deploy_host::{parse_release_receipt, Step, Sys};
use super::deploy_post::{apply, PostState};
use super::deploy_post_tests::{clock, gate, target, Host, Rows, REV};
use super::deploy_run::RunRead;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

struct MockSys {
    home: PathBuf,
    head: String,
    out: String,
    ok: bool,
}

impl Sys for MockSys {
    fn run(&self, argv: &[&str]) -> Result<(bool, String), String> {
        Ok(match argv {
            [_, _, _, "rev-parse", "HEAD"] => (true, format!("{}\n", self.head)),
            [_, _, _, "merge-base", "--is-ancestor", ..] => (true, String::new()),
            ["host-sync", "--check-release", ..] => (self.ok, self.out.clone()),
            _ => (true, String::new()),
        })
    }

    fn home(&self) -> PathBuf {
        self.home.clone()
    }
}

#[test]
fn deploy_sequence_reads_receipt_schema_1_and_2() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(repo.join("rust")).unwrap();
    let head = "a".repeat(40);
    let sha = "b".repeat(64);
    let schema1 = serde_json::json!({
        "status": "current",
        "schema": 1,
        "head": head,
        "build_head": head,
        "rust_tree": "c".repeat(40),
        "binaries": {"plangraph": sha}
    });
    let schema2 = serde_json::json!({
        "schema": 2,
        "build_head": head,
        "rust_tree": "c".repeat(40),
        "binaries": {"plangraph": {"sha256": sha, "release_stamp": "d".repeat(64)}}
    });
    for payload in [&schema1, &schema2] {
        assert!(parse_release_receipt(payload, "plangraph", Some(&head)));
        let sys = MockSys {
            home: dir.path().to_path_buf(),
            head: head.clone(),
            out: payload.to_string(),
            ok: true,
        };
        let step = Step {
            sys: &sys,
            repo: repo.clone(),
            rev: head.clone(),
        };
        assert_eq!(step.read("bin:plangraph").unwrap().is_active, "installed");
    }
    let bad_schema = serde_json::json!({
        "schema": 3,
        "build_head": head,
        "binaries": {"plangraph": sha}
    });
    assert!(!parse_release_receipt(
        &bad_schema,
        "plangraph",
        Some(&head)
    ));
    let wrong_head = serde_json::json!({
        "schema": 2,
        "build_head": "e".repeat(40),
        "binaries": {"plangraph": {"sha256": sha, "release_stamp": "d".repeat(64)}}
    });
    assert!(!parse_release_receipt(
        &wrong_head,
        "plangraph",
        Some(&head)
    ));
}

#[test]
fn release_receipt_requires_head_when_expected() {
    let head = "a".repeat(40);
    let mut payload = serde_json::json!({
        "schema": 1,
        "binaries": {"plangraph": "b".repeat(64)}
    });
    assert!(!parse_release_receipt(&payload, "plangraph", Some(&head)));
    assert!(parse_release_receipt(&payload, "plangraph", None));
    payload["head"] = serde_json::json!(head);
    assert!(parse_release_receipt(&payload, "plangraph", Some(&head)));
}

fn git_cmd(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap().trim().into()
}

#[test]
fn rollout_attributes_every_plan_item_to_a_deploy_row_or_no_deploy_line() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git_cmd(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("README.md"), "seed\n").unwrap();
    git_cmd(&repo, &["add", "-A"]);
    git_cmd(
        &repo,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            "seed",
        ],
    );
    let base = git_cmd(&repo, &["rev-parse", "HEAD"]);

    std::fs::create_dir_all(repo.join("deploy/systemd")).unwrap();
    std::fs::write(
        repo.join("deploy/systemd/pg-x.service"),
        "[Service]\nExecStart=/bin/true\n",
    )
    .unwrap();
    git_cmd(&repo, &["add", "-A"]);
    git_cmd(
        &repo,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            "ship unit\n\nPlan-Item: demo:UNIT\nDeploy: alpha",
        ],
    );

    std::fs::create_dir_all(repo.join("docs")).unwrap();
    std::fs::write(repo.join("docs/guide.md"), "# guide\n").unwrap();
    git_cmd(&repo, &["add", "-A"]);
    git_cmd(
        &repo,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            "docs only\n\nPlan-Item: demo:DOCS",
        ],
    );
    let head = git_cmd(&repo, &["rev-parse", "HEAD"]);

    let parts = derive_landed(&repo, &base, &head).unwrap();
    let authorized = BTreeSet::from(["alpha".to_string()]);
    let plan = plan_with_roles(
        &parts,
        &BTreeMap::new(),
        &authorized,
        &RoleHosts::new(),
        &NoProbe,
    );
    assert_eq!(plan.targets.len(), 1);
    assert_eq!(plan.targets[0].family, "pg-x.service");
    assert_eq!(
        plan.targets[0].items,
        BTreeSet::from(["demo:UNIT".to_string()])
    );
    assert_eq!(
        plan.no_deploy_items,
        BTreeSet::from(["demo:DOCS".to_string()])
    );

    let plan_file = dir.path().join("plan.json");
    let state_file = dir.path().join("apply.state.json");
    std::fs::write(&plan_file, serde_json::to_vec(&plan).unwrap()).unwrap();
    let preview = super::deploy_apply::run_cli(
        &[
            ("plan", plan_file.display().to_string()),
            ("landed-head", head.clone()),
            ("state", state_file.display().to_string()),
            ("repo", repo.display().to_string()),
        ]
        .map(|(k, v)| (k.to_owned(), v))
        .into(),
    )
    .unwrap();
    assert!(
        preview.contains(&"no-deploy demo:DOCS".to_string()),
        "{preview:?}"
    );

    let mut host = Host::default();
    host.runs.insert(
        "pg-x.service".into(),
        RunRead {
            is_active: "active".into(),
            result: Some("success".into()),
            exec_main_exit_timestamp: None,
            oneshot: false,
            invocation: Some("inv-2".into()),
        },
    );
    let rows = Rows::default();
    let mut state = PostState::default();
    let mut gate = gate();
    gate.revision = head;
    apply(
        &plan.run_targets(),
        &gate,
        &host,
        &rows,
        &mut state,
        &mut |_| Ok(()),
    )
    .unwrap();
    let written = rows.0.borrow();
    assert_eq!(written.len(), 1);
    assert_eq!(written[0].key, "demo:UNIT");
    assert_eq!(written[0].unit, "pg-x.service");
    assert_eq!(written[0].host, "alpha");
    let _ = (clock, target("x", "y", &[]), REV);
}

#[test]
fn rollout_steps_write_telemetry_and_notify_on_failure() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let out = super::cli::run(
        home,
        &[
            "deploy-apply".into(),
            "--plan".into(),
            home.join("missing-plan.json").display().to_string(),
            "--landed-head".into(),
            "a".repeat(40),
            "--state".into(),
            home.join("state.json").display().to_string(),
        ],
    );
    assert_eq!(out, 3);
    let log =
        std::fs::read_to_string(home.join(".local/state/plangraph/site-commands.jsonl")).unwrap();
    assert!(
        log.contains("\"command\":\"land-train-deploy-apply\""),
        "{log}"
    );
    assert!(log.contains("\"outcome\":\"error\""), "{log}");
    let outbox = home.join(".local/state/plangraph/watchdog/outbox");
    let files: Vec<_> = std::fs::read_dir(&outbox)
        .unwrap()
        .filter_map(Result::ok)
        .collect();
    assert_eq!(files.len(), 1);
    let alert: serde_json::Value =
        serde_json::from_slice(&std::fs::read(files[0].path()).unwrap()).unwrap();
    assert_eq!(alert["rule"], "train-deploy-failed");
    assert_eq!(alert["recipient"], "routing");
}
