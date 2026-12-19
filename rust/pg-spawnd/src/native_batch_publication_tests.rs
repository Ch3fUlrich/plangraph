use super::tests::{args, fixture, git, host, node, services, ITEMS};
use super::*;
use crate::native_writer_host::test_seam;
use pg_spawnd::step_runner::StageSink;
use pg_worker_core::{
    cargo_build_target::Placement, executable_test_support::write_private_executable,
};
use std::fs;

/// Drive authority and replay through the production Actions publisher.
pub(super) fn check_accepted_review_publication() {
    let (root, run, tools) = fixture();
    let repo = root.path().join("repo");
    let brief = root.path().join("brief.md");
    fs::write(&brief, "fixture prompt\n").unwrap();
    let provider = tools.join("provider");
    write_private_executable(&provider, "#!/bin/sh\nexit 0\n");
    let head = git(&repo, &["rev-parse", "HEAD"]);
    fs::create_dir_all(run.join("cargo")).unwrap();
    let record = json!({
        "run_id":"run-fixture","run_kind":"native-codex","host":"fixture","status":"running",
        "repo":repo,"cwd":repo,"review_dir":run.join("reviews"),
        "tool_path":format!("{}:/usr/bin:/bin", tools.display()),
        "base_ref":"refs/heads/main",
        "cargo_build": Placement::legacy(run.join("cargo")),
    });
    fs::write(run.join("record.json"), record.to_string()).unwrap();
    let args = args(&run, &repo, &brief, &provider, &head);
    let items: Vec<String> = ITEMS.map(str::to_owned).into();
    test_seam::install(None, Some(node("accept_review_stand_in")));
    let mut host = host(root.path(), &run, &repo, &tools);
    host.push_ref = Some("refs/heads/lane/fixture".into());
    let mut actions = Actions::new(
        host,
        record.clone(),
        services(root.path(), &run, &tools, &head),
        &args,
        "lane/fixture".into(),
    );
    actions.claim(&items).unwrap();
    let checks = actions.fast_checks(&head).unwrap();
    let accepted = actions.review(&head, &checks.stamp).unwrap();
    assert!(matches!(accepted.verdict, Verdict::Accept));

    // Keep a hosted identity for authority and forge lookup. The transport itself stays local.
    let forge = &head[..12];
    let hosted = format!("https://{forge}/demo/repo.git");
    git(&repo, &["remote", "set-url", "origin", &hosted]);
    write_private_executable(tools.join("git"), format!(
        concat!(
            "#!/bin/sh\n",
            "if [ \"$1\" = -C ]; then repo=$2; verb=$3; else repo=$PWD; verb=$1; fi\n",
            "case \"$verb\" in\n",
            "  remote) command -p git \"$@\";;\n",
            "  *) command -p git -c \"url.$(dirname \"$repo\")/origin.git.insteadOf={}\" \"$@\";;\n",
            "esac\n",
        ),
        hosted,
    ));
    write_private_executable(
        repo.join(".git/hooks/pre-push"),
        "#!/bin/sh\nprintf '%s\\n' hook >>.git/fixture-hooks\n",
    );
    write_private_executable(tools.join("gh"), "#!/bin/sh\nexit 73\n");
    let mut sink = PublicationSink::default();
    let parked = actions
        .push_attempt(&head, &checks.stamp, &accepted.review, &mut sink)
        .unwrap_err();
    assert!(parked.contains("gh exited 73"), "{parked}");
    let saved = sink.publication(None).unwrap().unwrap();
    assert_eq!(saved["authority"]["target"], "refs/heads/lane/fixture");
    assert_eq!(
        saved["authority"]["repository"],
        format!("{forge}/demo/repo")
    );
    assert_eq!(saved["pending"]["entered_git"], true);
    assert_eq!(
        sink.writes, 2,
        "bind and enter Git are saved before draft lookup"
    );

    let mut changed = saved.clone();
    changed["authority"]["authorization"] = json!("other-acceptance");
    sink.publication(Some(&changed)).unwrap();
    let refusal = actions
        .push_attempt(&head, &checks.stamp, &accepted.review, &mut sink)
        .unwrap_err();
    assert!(
        refusal.contains("differs from the saved accepted attempt"),
        "{refusal}"
    );
    sink.publication(Some(&saved)).unwrap();
    let row = json!([{"number":7, "headRefName":"lane/fixture", "headRefOid":head,
        "isCrossRepository":false, "isDraft":true, "state":"OPEN"}]);
    write_private_executable(
        tools.join("gh"),
        format!("#!/bin/sh\n[ \"$2\" = list ] || exit 74\nprintf '%s\\n' '{row}'\n",),
    );
    let pushed = actions
        .push_attempt(&head, &checks.stamp, &accepted.review, &mut sink)
        .unwrap()
        .unwrap();
    assert_eq!(pushed.pr, 7);
    assert_eq!(
        sink.writes, 4,
        "verified replay did not save or enter Git again"
    );
    assert_eq!(
        fs::read_to_string(repo.join(".git/fixture-hooks")).unwrap(),
        "hook\n"
    );
    assert_eq!(
        git(
            &root.path().join("origin.git"),
            &["rev-parse", "refs/heads/lane/fixture"]
        ),
        head
    );
    assert_eq!(actions.record["review"]["verdict"], "ACCEPT");
    assert_eq!(
        actions.record["reviews"][0]["head_acceptance"]["head"],
        head
    );
    test_seam::install(None, None);
}

/// Round-trip the same publication payload that the step runner stores in its push intent.
#[derive(Default)]
struct PublicationSink {
    stored: Option<Vec<u8>>,
    writes: usize,
}

impl pg_spawnd::step_runner::StageSink for PublicationSink {
    fn publication(&mut self, updated: Option<&Value>) -> Result<Option<Value>, String> {
        if let Some(value) = updated {
            self.stored = Some(serde_json::to_vec(value).unwrap());
            self.writes += 1;
        }
        Ok(self
            .stored
            .as_deref()
            .map(|bytes| serde_json::from_slice(bytes).unwrap()))
    }

    fn record(&mut self, _: &BatchSteps) -> Result<(), String> {
        Ok(())
    }
}
