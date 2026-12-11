//! Finish flow with the real keeper trailer reader and GO-row checker.

#[path = "../../../test_support/python.rs"]
pub(super) mod test_python;

use super::*;

/// The regular flow fixture with a real train checkout and the real Keeper parser.
struct TrainHost {
    fake: Fake,
    head: String,
}

impl Host for TrainHost {
    fn run(&mut self, command: Command) -> Result<String, String> {
        let mut python = test_python::command();
        match command.get_program().to_str() {
            Some("gh") if command.get_args().next().is_some_and(|arg| arg == "pr") => {
                return self
                    .fake
                    .run(command)
                    .map(|out| out.replace(HEAD, &self.head));
            }
            Some("keeper-router") => {
                python
                    .args(["-m", "plangraph.keeper.cli"])
                    .args(command.get_args());
            }
            _ if command.get_args().next().is_some_and(|arg| arg == "-B") => {
                python.args(command.get_args());
            }
            _ => return self.fake.run(command),
        }
        RealHost.run(python)
    }

    fn tests_run(&mut self, slug: &str, branch: &str, head: &str) -> Result<Option<Run>, String> {
        assert_eq!(head, self.head);
        self.fake.tests_run(slug, branch, HEAD).map(|run| {
            run.map(|mut run| {
                run.head_sha.clone_from(&self.head);
                run
            })
        })
    }

    fn wait_pr(&mut self, slug: &str, pr: u64, workflow: &str, deadline: Duration) -> Outcome {
        self.fake.wait_pr(slug, pr, workflow, deadline)
    }

    fn time(&self) -> String {
        self.fake.time()
    }
}

/// Both finish and its GO-row validator read the same real commit history.
#[test]
fn finish_checks_legacy_bare_trailers_by_their_qualified_twins() {
    let fx = fixture();
    let commit = |message: &str| {
        sh_git(
            &fx.train,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
                "commit",
                "--allow-empty",
                "-qm",
                message,
            ],
        );
        sh_git(&fx.train, &["rev-parse", "HEAD"])
    };
    let mut opts = args(&fx, false);
    opts.previous_main = commit("base");
    let mut host = TrainHost {
        fake: Fake::new(),
        head: commit("deliver\n\nPlan-Item: ITEM\nPlan-Item: plangraph:ITEM"),
    };
    let text = finish(&opts, &mut host).unwrap().join("\n");
    assert!(text.contains("GO-KEYS [plangraph:ITEM]"), "{text}");
    assert!(text.contains("go-row check: accept"), "{text}");

    let orphan = commit("orphan\n\nPlan-Item: ORPHAN");
    host.head.clone_from(&orphan);
    let error = finish(&opts, &mut host).unwrap_err();
    assert!(
        error.contains(&orphan) && error.contains("ORPHAN"),
        "{error}"
    );
}
