use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::Command;

#[test]
fn land_cli_fixture() {
    if let Ok(args) = std::env::var("PG_DEPLOY_PATH_TEST_ARGS") {
        let args: Vec<String> = serde_json::from_str(&args).unwrap();
        std::process::exit(super::cli::run(Path::new("."), &args));
    }
}

fn land(dir: &Path, args: &[&str]) -> std::process::Output {
    // Run the CLI with its own working directory and environment.
    Command::new(std::env::current_exe().unwrap())
        .current_dir(dir)
        .args([
            "--exact",
            "land::deploy_path_tests::land_cli_fixture",
            "--nocapture",
        ])
        .env(
            "PG_DEPLOY_PATH_TEST_ARGS",
            serde_json::to_string(args).unwrap(),
        )
        .env("PG_LAND_DEPLOY", "dry-run")
        .output()
        .unwrap()
}

#[test]
fn deploy_plan_atomically_replaces_a_bare_relative_output() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    let git = || {
        let mut command = Command::new("git");
        command
            .current_dir(cwd)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1");
        command
    };
    let init = git().args(["init", "-q", "--template="]).output().unwrap();
    assert!(init.status.success(), "{init:?}");
    let commit = git()
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "fixture",
        ])
        .output()
        .unwrap();
    assert!(commit.status.success(), "{commit:?}");
    fs::write(cwd.join("plan.json"), b"old plan").unwrap();
    fs::hard_link(cwd.join("plan.json"), cwd.join("old.json")).unwrap();
    let output = land(
        cwd,
        &[
            "deploy-plan",
            "--repo",
            ".",
            "--base",
            "HEAD",
            "--head",
            "HEAD",
            "--plan-out",
            "plan.json",
        ],
    );
    assert!(output.status.success(), "{output:?}");
    let plan: serde_json::Value =
        serde_json::from_slice(&fs::read(cwd.join("plan.json")).unwrap()).unwrap();
    assert_eq!(plan["targets"], serde_json::json!([]));
    assert_eq!(fs::read(cwd.join("old.json")).unwrap(), b"old plan");
}

#[test]
fn deploy_apply_and_train_refuse_nonregular_state_paths() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    let plan = cwd.join("fixture.plan.json");
    let state = cwd.join("fixture.state.json");
    fs::write(cwd.join("regular.json"), "{}").unwrap();
    for target in [Some("regular.json"), Some("absent.json"), None] {
        if let Some(target) = target {
            symlink(target, &state).unwrap();
        } else {
            fs::create_dir(&state).unwrap();
        }
        fs::write(&plan, r#"{"targets":[],"blockers":[]}"#).unwrap();
        let direct = land(
            cwd,
            &[
                "deploy-apply",
                "--plan",
                "fixture.plan.json",
                "--landed-head",
                "fixture",
                "--state",
                "fixture.state.json",
            ],
        );
        let train = |plan_present| {
            let output = land(
                cwd,
                &[
                    "deploy-train",
                    "--base",
                    "fixture",
                    "--merge",
                    "fixture",
                    "--train-head",
                    "fixture",
                    "--state-dir",
                    ".",
                ],
            );
            assert!(output.status.success(), "{output:?}");
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                stdout.contains("deploy dry run failed")
                    && stdout.contains("fixture.state.json: target must be a regular file"),
                "state target {target:?}, plan present {plan_present}: {stdout}"
            );
        };
        train(true);
        fs::remove_file(&plan).unwrap();
        train(false);
        assert!(!plan.exists());
        assert!(!direct.status.success(), "{direct:?}");
        let stderr = String::from_utf8_lossy(&direct.stderr);
        assert!(
            stderr.contains("fixture.state.json: target must be a regular file"),
            "{stderr}"
        );
        if target.is_some() {
            fs::remove_file(&state).unwrap();
        } else {
            fs::remove_dir(&state).unwrap();
        }
    }
}
