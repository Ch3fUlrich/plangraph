use plangraph_cli::land::{
    build::{build, BuildInput},
    deploy::{DeployPlan, Target},
    git::out,
    train::{Parent, PartIn, PartReceipt},
};
use std::{fs, path::Path, process::Command};

/// Commit one fixture file onto the current topic branch.
fn commit(repo: &Path, name: &str, contents: &str, message: &str) -> String {
    let path = repo.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
    out(repo, &["add", "--", name]).unwrap();
    out(repo, &["commit", "-qm", message]).unwrap();
    out(repo, &["rev-parse", "HEAD"]).unwrap()
}

/// Bind a READY fixture part to its original head and its accepted writer range.
fn part(pr: u64, head: &str, base: &str, parent: Option<Parent>) -> PartIn {
    PartIn {
        pr,
        head: head.into(),
        parent,
        receipt: PartReceipt {
            run_id: format!("run-fixture{pr}"),
            head: head.into(),
            writer_run_id: None,
        },
        own_base: Some(base.into()),
    }
}

/// Compare the host, item and part that will receive each target's deploy evidence.
fn target(unit: &str, host: &str, item: &str, part: u64) -> Target {
    Target {
        family: unit.into(),
        host: host.into(),
        parts: vec![part],
        items: [item.to_owned()].into(),
    }
}

#[test]
fn rebuilt_train_uses_replayed_parts_and_their_resolution_paths() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    out(repo, &["init", "-qb", "main"]).unwrap();
    let base = commit(repo, "README.md", "base\n", "base");
    let writer_base = commit(
        repo,
        "inherited.txt",
        "the train does not replay this\n",
        "inherited\n\nPlan-Item: demo:INHERITED\nDeploy: gamma",
    );
    let binary = "rust/newbin/src/main.rs";
    let first = commit(
        repo,
        binary,
        "fn main() {}\n",
        "add\n\nPlan-Item: demo:A\nDeploy: alpha",
    );
    let second = commit(
        repo,
        binary,
        "fn main() { run() }\n",
        "edit\n\nPlan-Item: demo:B\nDeploy: beta",
    );
    let mut manifest = build(&BuildInput {
        repo,
        build: "fixture".into(),
        base,
        parts: vec![
            part(1, &first, &writer_base, None),
            part(
                2,
                &second,
                &first,
                Some(Parent {
                    pr: 1,
                    head: first.clone(),
                }),
            ),
        ],
        attributes: String::new(),
        cap: None,
        resolutions: vec![],
        protected: vec![],
    })
    .unwrap()
    .manifest
    .unwrap();

    // Materialize a service added to the second part's merge tree by its resolution.
    out(repo, &["checkout", "-q", "--detach", &manifest.train_sha]).unwrap();
    let path = "deploy/systemd/resolution.service";
    fs::create_dir_all(repo.join("deploy/systemd")).unwrap();
    fs::write(repo.join(path), "[Service]\n").unwrap();
    out(repo, &["add", "--", path]).unwrap();
    let tree = out(repo, &["write-tree"]).unwrap();
    let replayed = manifest.parts[1].replayed.as_deref().unwrap();
    let resolved = out(
        repo,
        &[
            "commit-tree",
            &tree,
            "-p",
            &manifest.merges[0],
            "-p",
            replayed,
            "-m",
            "Resolve part 2",
        ],
    )
    .unwrap();
    manifest.merges[1] = resolved.clone();
    manifest.train_sha = resolved;

    let manifest_path = repo.join("manifest.json");
    let plan_path = repo.join("plan.json");
    fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_plangraph"))
        .args(["land-train", "deploy-plan", "--repo"])
        .arg(repo)
        .arg("--manifest")
        .arg(manifest_path)
        .args(["--authorized-hosts", "alpha,beta", "--plan-out"])
        .arg(&plan_path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let plan: DeployPlan = serde_json::from_slice(&fs::read(plan_path).unwrap()).unwrap();
    assert_eq!(
        plan.targets,
        [
            target("bin:newbin", "alpha", "demo:A", 1),
            target("bin:newbin", "beta", "demo:B", 2),
            target("resolution.service", "beta", "demo:B", 2),
        ]
    );
    assert!(plan.blockers.is_empty(), "{plan:?}");
    assert!(plan.no_deploy_items.is_empty(), "{plan:?}");
}

/// Every landed binary gets the keys of the commits that touched its crate.
#[test]
fn landed_train_attributes_each_binary_to_its_own_items_on_every_host() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    out(repo, &["init", "-qb", "main"]).unwrap();
    let bins = [
        ("worker-core", "pg-worker-core", "pg-disk-hygiene", "DISK"),
        ("pg-spawnd", "pg-spawnd", "pg-spawnd", "SPAWN"),
        ("plangraph-cli", "plangraph-cli", "plangraph", "CLI"),
    ];
    let mut manifest = String::new();
    for (directory, package, bin, _) in bins {
        manifest.push_str(&format!(
            "\n[[binary]]\npackage = {package:?}\nbin = {bin:?}\nhosts = [\"worker\"]\nfirst_run = \"fixture\"\n"
        ));
        commit(
            repo,
            &format!("rust/{directory}/Cargo.toml"),
            &format!(
                "[package]\nname = {package:?}\n[package.metadata.plangraph]\nhost-binaries = [{bin:?}]\n"
            ),
            "register crate",
        );
    }
    let base = commit(repo, "deploy/manifest.toml", &manifest, "register binaries");
    for (directory, _, _, item) in bins {
        commit(
            repo,
            &format!("rust/{directory}/src/lib.rs"),
            "pub fn fixture() {}\n",
            &format!("update crate\n\nPlan-Item: demo:{item}"),
        );
    }
    let plan_path = repo.join("plan.json");
    let head = out(repo, &["rev-parse", "HEAD"]).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_plangraph"))
        .args(["land-train", "deploy-plan", "--repo"])
        .arg(repo)
        .args([
            "--base",
            &base,
            "--head",
            &head,
            "--role-hosts",
            "alpha=worker,beta=worker",
            "--plan-out",
        ])
        .arg(&plan_path)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let plan: DeployPlan = serde_json::from_slice(&fs::read(plan_path).unwrap()).unwrap();
    let expected: Vec<Target> = bins
        .into_iter()
        .flat_map(|(_, _, bin, item)| {
            ["alpha", "beta"]
                .map(|host| target(&format!("bin:{bin}"), host, &format!("demo:{item}"), 0))
        })
        .collect();
    assert_eq!(plan.targets, expected);
    assert!(plan.blockers.is_empty(), "{plan:?}");
}
