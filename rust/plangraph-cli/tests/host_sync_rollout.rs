#![cfg(unix)]

use pg_worker_core::executable_test_support::write_executable;
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};
#[path = "../../test_support/keeper_schema.rs"]
mod keeper_schema_fixture;
#[path = "host_sync_rollout/review.rs"]
mod review;

struct Fixture {
    temp: tempfile::TempDir,
    home: PathBuf,
    repo: PathBuf,
    tools: PathBuf,
    shared: PathBuf,
    config: PathBuf,
    base: String,
    tip: String,
}

impl Fixture {
    /// Set up two commits and a local origin whose main is newer than the host checkout.
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let repo = temp.path().join("repo");
        let tools = temp.path().join("tools");
        let shared = temp.path().join("shared");
        let config = temp.path().join("rollout.json");
        for dir in [&home, &repo, &tools, &shared] {
            fs::create_dir(dir).unwrap();
        }
        for program in ["cat", "chmod", "git", "mkdir", "mv", "python3"] {
            std::os::unix::fs::symlink(Path::new("/usr/bin").join(program), tools.join(program))
                .unwrap();
        }
        Self::git_at(&repo, &["init", "-qb", "main"]);
        fs::create_dir_all(repo.join("rust")).unwrap();
        fs::create_dir_all(repo.join("deploy/systemd")).unwrap();
        fs::write(repo.join("deploy/manifest.toml"), "# fixture\n").unwrap();
        fs::write(repo.join("rust/source"), "old").unwrap();
        fs::write(repo.join("deploy/systemd/fixture.service"), "old unit").unwrap();
        let commit = |label| {
            Self::git_at(&repo, &["add", "."]);
            Self::git_at(
                &repo,
                &[
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=fixture@example.invalid",
                    "commit",
                    "-qm",
                    label,
                ],
            );
            Self::git_at(&repo, &["rev-parse", "HEAD"])
        };
        let base = commit("before");
        fs::write(repo.join("rust/source"), "new").unwrap();
        fs::write(repo.join("deploy/systemd/fixture.service"), "new unit").unwrap();
        let tip = commit("after");
        let remote = temp.path().join("origin");
        Self::git_at(temp.path(), &["clone", "-q", "--bare", "repo", "origin"]);
        Self::git_at(
            &repo,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        Self::git_at(&repo, &["reset", "--keep", &base]);
        write_executable(
            tools.join("gh"),
            r#"#!/bin/sh
set -eu
case "$*" in
  *required_status_checks*) printf '{"checks":[{"context":"ci","app_id":42}]}\n' ;;
  *check-runs*) cat "$HOME/checks" ;;
  *pulls\?*) printf '[{"number":19}]\n' ;;
  *pulls/19) if [ -e "$HOME/remove-gh" ]; then mv "$HOME/../tools/gh" "$HOME/../tools/gh.saved"; fi; cat "$HOME/pulls" ;;
  'api graphql'*) printf 'revert\n' >> "$HOME/requests"; printf '{"data":{"revertPullRequest":{"revertPullRequest":{"number":19}}}}\n' ;;
  *) exit 88 ;;
esac
"#,
        );
        let fixture = Self {
            temp,
            home,
            repo,
            tools,
            shared,
            config,
            base,
            tip,
        };
        fs::write(
            fixture.home.join("pulls"),
            json!({
                "merge_commit_sha": fixture.tip, "merged": true,
                "base": {"ref": "main", "repo": {"full_name": "example/fixture"}},
                "node_id": "fixture-pull"
            })
            .to_string(),
        )
        .unwrap();
        write_executable(fixture.tools.join("systemctl"), "#!/bin/sh\nexit 0\n");
        write_executable(fixture.tools.join("fixture-whoami"), "#!/bin/sh\nexit 0\n");
        write_executable(
            fixture.tools.join("fixture-spawn"),
            "#!/bin/sh\nif [ -e \"$HOME/broken\" ]; then echo fixture failure >&2; exit 1; fi\n",
        );
        write_executable(
            fixture.tools.join("cargo"),
            r#"#!/bin/sh
set -eu
if [ "$1" = metadata ]; then
  printf '{"packages":[{"name":"fixture","metadata":{"plangraph":{"host-binaries":["fixture-bin"]}},"targets":[{"name":"fixture-bin","kind":["bin"]}]}]}\n'
else
  mkdir -p "$CARGO_TARGET_DIR/release"
  printf '#!/bin/sh\n# candidate\nexit 0\n' > "$CARGO_TARGET_DIR/release/fixture-bin"
  chmod 755 "$CARGO_TARGET_DIR/release/fixture-bin"
fi
"#,
        );
        fixture.configure("first", "first");
        fixture
    }

    /// Set the host and canary names for the same shared release store.
    fn configure(&self, host: &str, canary: &str) {
        fs::write(
            &self.config,
            json!({
                "repo": self.repo, "shared_state": self.shared,
                "host": host, "canary": canary, "github_repo": "example/fixture",
                "whoami": ["fixture-whoami", "whoami"], "spawn": ["fixture-spawn", "--dry-run"],
                "units": ["fixture.service"]
            })
            .to_string(),
        )
        .unwrap();
    }

    /// Record the CI state shown by the fake GitHub API for the exact main tip.
    fn checks(&self, conclusion: Option<&str>) {
        let checks = conclusion
            .map(|conclusion| {
                json!({
                    "head_sha": self.tip, "name": "ci", "app": {"id": 42},
                    "status": "completed", "conclusion": conclusion
                })
            })
            .into_iter()
            .collect::<Vec<_>>();
        fs::write(
            self.home.join("checks"),
            json!({"check_runs": checks}).to_string(),
        )
        .unwrap();
    }

    /// Run either the release cycle or the inbox in the same isolated home.
    fn command(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_plangraph"))
            .env_clear()
            .env("HOME", &self.home)
            .env("CARGO_TARGET_DIR", self.home.join("target"))
            .env("PLANGRAPH_CARGO_TARGET_DIR", self.home.join("target"))
            .env("PATH", &self.tools)
            .current_dir(self.temp.path())
            .args(args)
            .output()
            .unwrap()
    }

    /// Invoke the entry point installed in the timer.
    fn run(&self) -> Output {
        self.command(&["host-sync", "run", self.config.to_str().unwrap()])
    }

    /// Read git in a fixture checkout and return its stdout.
    fn git_at(repo: &Path, args: &[&str]) -> String {
        let result = Command::new("git")
            .current_dir(repo)
            .args(args)
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        String::from_utf8(result.stdout).unwrap().trim().into()
    }
}

#[test]
fn failed_health_restores_checkout_binary_and_unit_and_requests_one_revert() {
    let fixture = Fixture::new();
    fixture.checks(Some("success"));
    let binary = fixture.home.join(".local/bin/fixture-bin");
    let unit = fixture.home.join(".config/systemd/user/fixture.service");
    fs::create_dir_all(binary.parent().unwrap()).unwrap();
    fs::create_dir_all(unit.parent().unwrap()).unwrap();
    let old_binary = "#!/bin/sh\n# previous release\nexit 0\n";
    write_executable(&binary, old_binary);
    fs::write(&unit, "old installed unit").unwrap();
    fs::write(fixture.home.join("broken"), "").unwrap();

    let failure = fixture.run();
    assert_eq!(failure.status.code(), Some(1), "{failure:?}");
    let error = String::from_utf8_lossy(&failure.stderr);
    assert!(
        error.contains("dry-run-spawn") && error.contains("fixture failure"),
        "{failure:?}"
    );
    assert_eq!(
        Fixture::git_at(&fixture.repo, &["rev-parse", "HEAD"]),
        fixture.base
    );
    assert_eq!(fs::read_to_string(binary).unwrap(), old_binary);
    assert_eq!(fs::read_to_string(unit).unwrap(), "old installed unit");
    let again = fixture.run();
    assert_eq!(again.status.code(), Some(1), "{again:?}");
    assert!(String::from_utf8_lossy(&again.stderr).contains("marked this release bad"));
    assert_eq!(
        fs::read_to_string(fixture.home.join("requests")).unwrap(),
        "revert\n"
    );
}

#[test]
fn keeper_schema_change_is_held_before_checkout_or_install() {
    let mut fixture = Fixture::new();
    Fixture::git_at(&fixture.repo, &["reset", "--keep", &fixture.tip]);
    let schema = fixture.repo.join("src/plangraph/keeper/schema_pg.py");
    fs::create_dir_all(schema.parent().unwrap()).unwrap();
    fs::write(schema, keeper_schema_fixture::registry([1])).unwrap();
    Fixture::git_at(&fixture.repo, &["add", "src"]);
    Fixture::git_at(
        &fixture.repo,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            "schema",
        ],
    );
    fixture.tip = Fixture::git_at(&fixture.repo, &["rev-parse", "HEAD"]);
    Fixture::git_at(
        &fixture.temp.path().join("origin"),
        &["fetch", "../repo", "main:main"],
    );
    Fixture::git_at(&fixture.repo, &["reset", "--keep", &fixture.base]);
    fixture.checks(Some("success"));

    let output = fixture.run();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("held release with Keeper schema change"),
        "{output:?}"
    );
    assert_eq!(
        Fixture::git_at(&fixture.repo, &["rev-parse", "HEAD"]),
        fixture.base
    );
    assert!(!fixture.home.join(".local/bin/fixture-bin").exists());
    assert!(!fixture.home.join("requests").exists());
}

#[test]
fn refuses_failed_or_missing_ci_and_counts_the_same_failed_step_in_the_inbox() {
    let fixture = Fixture::new();
    fixture.checks(Some("failure"));
    for _ in 0..2 {
        let result = fixture.run();
        assert_eq!(result.status.code(), Some(1), "{result:?}");
        assert_eq!(
            Fixture::git_at(&fixture.repo, &["rev-parse", "HEAD"]),
            fixture.base
        );
    }
    let inbox = fixture.command(&["oversight", "inbox", "--role", "attended-impl", "--json"]);
    assert!(inbox.status.success(), "{inbox:?}");
    let out = String::from_utf8(inbox.stdout).unwrap();
    let rows: Value = serde_json::from_str(out.split_once('\n').unwrap().1).unwrap();
    assert_eq!(rows.as_array().unwrap().len(), 1);
    let row = &rows[0];
    assert_eq!(row["count"], 2);
    assert_eq!(row["host"], "first");
    assert_eq!(row["evidence"]["sha"], fixture.tip);
    assert_eq!(row["evidence"]["step"], "checks");
    assert!(row["evidence"]["error"]
        .as_str()
        .unwrap()
        .contains("required"));
}

#[test]
fn non_canary_does_not_install_until_its_canary_has_a_receipt() {
    let fixture = Fixture::new();
    fixture.checks(Some("success"));
    fixture.configure("second", "first");
    let result = fixture.run();
    assert!(result.status.success(), "{result:?}");
    assert!(
        String::from_utf8_lossy(&result.stdout).contains("canary"),
        "{result:?}"
    );
    assert_eq!(
        Fixture::git_at(&fixture.repo, &["rev-parse", "HEAD"]),
        fixture.base
    );
    fixture.configure("first", "first");
    let canary = fixture.run();
    assert!(canary.status.success(), "{canary:?}");
    fixture.configure("second", "first");
    let follower = fixture.run();
    assert!(follower.status.success(), "{follower:?}");
    assert_eq!(
        Fixture::git_at(&fixture.repo, &["rev-parse", "HEAD"]),
        fixture.tip
    );
}
