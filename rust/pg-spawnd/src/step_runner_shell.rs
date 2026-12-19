//! Shell-backed worktree and fast checks, plus draft lookup for a verified publication.

use crate::step_runner::{StageSink, StepActions};
use pg_worker_core::batch_steps::{
    BatchSteps, CiClass, Claim, FastChecks, Fix, Push, Review, ReviewOutcome, ReviewRouteCause,
    TrainJoin, Worktree, Write,
};
use std::path::{Path, PathBuf};

/// Runs one command in a directory; `Ok` is its stdout, `Err` its failure text.
pub trait CommandRunner {
    fn run(&mut self, dir: &Path, argv: &[String]) -> Result<String, String>;
}

pub struct SystemRunner;

impl CommandRunner for SystemRunner {
    fn run(&mut self, dir: &Path, argv: &[String]) -> Result<String, String> {
        let (program, args) = argv.split_first().ok_or("empty command")?;
        let out = std::process::Command::new(program)
            .args(args)
            .current_dir(dir)
            .output()
            .map_err(|err| format!("{program}: {err}"))?;
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        if out.status.success() {
            return Ok(stdout);
        }
        let tail: Vec<_> = String::from_utf8_lossy(&out.stderr)
            .lines()
            .chain(stdout.lines())
            .map(str::to_owned)
            .collect();
        let start = tail.len().saturating_sub(5);
        Err(format!(
            "{program} {}: {}",
            out.status,
            tail[start..].join(" | ")
        ))
    }
}

#[derive(Clone, Debug)]
pub struct ShellConfig {
    /// The checkout the worktree is created from.
    pub repo_dir: PathBuf,
    pub worktree_dir: PathBuf,
    /// Lane branch of the worktree and of the pull request.
    pub branch: String,
    /// Fast checks, run in order inside the worktree; each is one argv.
    pub checks: Vec<Vec<String>>,
    pub pr_title: String,
    pub pr_body: String,
}

pub struct ShellSteps<R: CommandRunner> {
    pub config: ShellConfig,
    pub runner: R,
}

fn argv(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| (*part).to_owned()).collect()
}

impl<R: CommandRunner> ShellSteps<R> {
    /// Settle a draft only in the repository whose branch was just verified by the publisher.
    pub fn publication_pr(
        &mut self,
        head: &str,
        repository: &str,
        base: Option<&str>,
    ) -> Result<u64, String> {
        let dir = &self.config.worktree_dir;
        verify_or_create_draft(
            &self.config.branch,
            head,
            repository,
            Draft {
                base,
                label: Some("land-part"),
                title: &self.config.pr_title,
                body: &self.config.pr_body,
            },
            |args| self.runner.run(dir, args),
        )
    }

    /// Create the worktree on a new lane branch at `base`. A failed add can leave a registered
    /// worktree (a failing post-checkout hook does), so it is removed and the branch is dropped
    /// when it still sits at `base`; the retry then starts clean.
    pub fn worktree(&mut self, base: &str) -> Result<Worktree, String> {
        let dir = self.config.worktree_dir.to_string_lossy().into_owned();
        let repo = self.config.repo_dir.clone();
        let branch = self.config.branch.clone();
        let prune = argv(&["git", "worktree", "prune"]);
        self.runner.run(&repo, &prune)?;
        let add = argv(&["git", "worktree", "add", "-b", &branch, &dir, base]);
        let create = pg_worker_core::work_copies::create(
            &repo,
            &self.config.worktree_dir,
            pg_worker_core::work_copies::Owner {
                kind: pg_worker_core::work_disks::CheckoutKind::Runs,
                run_id: None,
                item_keys: &[],
            },
            || self.runner.run(&repo, &add).map_err(std::io::Error::other),
        );
        if let Err(err) = create {
            // Cleanup is best effort; the add error is the one to report.
            let _ = pg_worker_core::work_copies::remove(&self.config.worktree_dir, || {
                self.runner
                    .run(
                        &repo,
                        &argv(&["git", "worktree", "remove", "--force", &dir]),
                    )
                    .map_err(std::io::Error::other)
            });
            let _ = self.runner.run(&repo, &prune);
            let at = self.runner.run(
                &repo,
                &argv(&["git", "rev-parse", &format!("refs/heads/{branch}")]),
            );
            if at.is_ok_and(|sha| sha.trim() == base) {
                let _ = self
                    .runner
                    .run(&repo, &argv(&["git", "branch", "-D", &branch]));
            }
            return Err(err.to_string());
        }
        Ok(Worktree { worktree: dir })
    }

    /// Run every check on exactly `head`; the stamp file is written only when all pass.
    pub fn fast_checks(&mut self, head: &str) -> Result<FastChecks, String> {
        let dir = self.config.worktree_dir.clone();
        let at = self
            .runner
            .run(&dir, &argv(&["git", "rev-parse", "HEAD"]))?;
        if at.trim() != head {
            return Err(format!("worktree is at {}, not {head}", at.trim()));
        }
        // The checks run on the files of the worktree, so they only speak for `head` when the
        // worktree holds nothing else.
        let dirty = self
            .runner
            .run(&dir, &argv(&["git", "status", "--porcelain"]))?;
        if !dirty.trim().is_empty() {
            return Err("worktree has uncommitted or untracked files".into());
        }
        // One receipt check per command that ran; the worktree being clean at `head` is itself one.
        let mut ran = vec![pg_worker_core::fast_check_stamp::Check {
            label: "head-pinned".into(),
            rc: 0,
            seconds: 0.0,
        }];
        for (index, check) in self.config.checks.clone().into_iter().enumerate() {
            let started = std::time::Instant::now();
            self.runner.run(&dir, &check)?;
            let program = check.first().map_or("check", String::as_str);
            let program = program.rsplit('/').next().unwrap_or(program);
            ran.push(pg_worker_core::fast_check_stamp::Check {
                label: format!(
                    "{}-{}",
                    index + 1,
                    program.replace(
                        |c: char| !c.is_ascii_alphanumeric() && c != '.' && c != '_',
                        "-"
                    )
                ),
                rc: 0,
                seconds: started.elapsed().as_secs_f64(),
            });
        }
        // The shared producer: the state file and the note that the lane push carries.
        let stamp = pg_worker_core::fast_check_stamp::publish(Path::new(&dir), head, &ran)?;
        Ok(FastChecks {
            stamp: stamp.to_string_lossy().into_owned(),
        })
    }
}

/// Verify an existing draft by repository, branch and head, or create on verified absence.
pub fn bound_draft_pr(
    branch: &str,
    head: Option<&str>,
    repository: Option<&str>,
    base: Option<&str>,
    title: &str,
    body: &str,
    run: impl FnMut(&[String]) -> Result<String, String>,
) -> Result<u64, String> {
    let (Some(head), Some(repository)) = (head, repository) else {
        return Err("draft pull request requires both head and repository".into());
    };
    verify_or_create_draft(
        branch,
        head,
        repository,
        Draft {
            base,
            label: None,
            title,
            body,
        },
        run,
    )
}

struct Draft<'a> {
    base: Option<&'a str>,
    label: Option<&'a str>,
    title: &'a str,
    body: &'a str,
}

/// Read the exact forge effect and create a draft only when the branch has no pull request.
fn verify_or_create_draft(
    branch: &str,
    head: &str,
    repository: &str,
    draft: Draft<'_>,
    mut run: impl FnMut(&[String]) -> Result<String, String>,
) -> Result<u64, String> {
    let list = argv(&[
        "gh",
        "pr",
        "list",
        "--repo",
        repository,
        "--head",
        branch,
        "--state",
        "all",
        "--json",
        "number,headRefName,headRefOid,isCrossRepository,isDraft,baseRefName,state",
    ]);
    let verify =
        |run: &mut dyn FnMut(&[String]) -> Result<String, String>| -> Result<Option<u64>, String> {
            let rows: Vec<serde_json::Value> = serde_json::from_str(&run(&list)?)
                .map_err(|_| "invalid pull request lookup for the accepted publication")?;
            match rows.as_slice() {
                [] => Ok(None),
                [row]
                    if row["headRefName"] == branch
                        && row["headRefOid"] == head
                        && row["isCrossRepository"] == false
                        && row["isDraft"] == true
                        && row["state"] == "OPEN"
                        && draft.base.is_none_or(|base| row["baseRefName"] == base) =>
                {
                    row["number"]
                        .as_u64()
                        .filter(|number| *number > 0)
                        .map(Some)
                        .ok_or_else(|| "missing draft pull request number".into())
                }
                _ => Err("draft pull request differs from the accepted publication".into()),
            }
        };
    if let Some(number) = verify(&mut run)? {
        return Ok(number);
    }
    let mut create = draft_args(branch, draft.base, draft.title, draft.body);
    create.extend(argv(&["--repo", repository]));
    if let Some(label) = draft.label {
        create.extend(argv(&["--label", label]));
    }
    let reply = run(&create);
    verify(&mut run)?.ok_or_else(|| {
        reply
            .err()
            .unwrap_or_else(|| "draft pull request creation is unconfirmed".into())
    })
}

/// Assemble the normal forge draft creation command.
fn draft_args(branch: &str, base: Option<&str>, title: &str, body: &str) -> Vec<String> {
    let mut args = argv(&[
        "gh", "pr", "create", "--draft", "--head", branch, "--title", title, "--body", body,
    ]);
    if let Some(base) = base {
        args.extend(argv(&["--base", base]));
    }
    args
}

/// The deterministic shell steps plus an implementation of everything else.
pub struct Composite<R: CommandRunner, A: StepActions> {
    pub shell: ShellSteps<R>,
    pub rest: A,
}

impl<R: CommandRunner, A: StepActions> StepActions for Composite<R, A> {
    fn restore(&mut self, steps: &BatchSteps) -> Result<(), String> {
        self.rest.restore(steps)
    }

    fn finish(&mut self, code: i32) -> Result<i32, String> {
        self.rest.finish(code)
    }

    fn claim(&mut self, items: &[String]) -> Result<Claim, String> {
        self.rest.claim(items)
    }
    fn worktree(&mut self, _claim: &str, base: &str) -> Result<Worktree, String> {
        self.shell.worktree(base)
    }
    fn write(&mut self, worktree: &str, brief: &str) -> Result<Write, String> {
        self.rest.write(worktree, brief)
    }
    fn fast_checks(&mut self, head: &str) -> Result<FastChecks, String> {
        self.shell.fast_checks(head)
    }
    fn review(&mut self, head: &str, stamp: &str) -> Result<Review, String> {
        self.rest.review(head, stamp)
    }
    /// Forward deferred results with the original checkpoint attempt.
    fn review_outcome(
        &mut self,
        head: &str,
        stamp: &str,
        index: usize,
        attempt: u32,
    ) -> Result<ReviewOutcome, String> {
        self.rest.review_outcome(head, stamp, index, attempt)
    }
    /// Ask the review provider to recover its matching durable deferral.
    fn recover_review_deferral(
        &mut self,
        steps: &BatchSteps,
        head: &str,
        stamp: &str,
        index: usize,
        attempt: u32,
    ) -> Result<Option<ReviewRouteCause>, String> {
        self.rest
            .recover_review_deferral(steps, head, stamp, index, attempt)
    }
    fn fix(&mut self, head: &str, session: &str, review: &str) -> Result<Fix, String> {
        self.rest.fix(head, session, review)
    }
    fn push_attempt(
        &mut self,
        head: &str,
        stamp: &str,
        review: &str,
        sink: &mut dyn StageSink,
    ) -> Result<Result<Push, String>, String> {
        self.rest.push_attempt(head, stamp, review, sink)
    }
    fn ci_class(&mut self, head: &str, pr: u64) -> Result<CiClass, String> {
        self.rest.ci_class(head, pr)
    }
    fn train_join(
        &mut self,
        head: &str,
        pr: u64,
        run: u64,
        attempt: u32,
    ) -> Result<TrainJoin, String> {
        self.rest.train_join(head, pr, run, attempt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A closed draft refuses publication without creating a replacement.
    #[test]
    fn bound_draft_lookup_refuses_closed_prs() {
        let head = "a".repeat(40);
        let mut lookups = 0;
        let pr = bound_draft_pr(
            "lane/fixture",
            Some(&head),
            Some("demo/repo"),
            None,
            "fixture",
            "fixture",
            |args| {
                lookups += 1;
                assert!(args.windows(2).any(|args| args == ["pr", "list"]));
                assert!(args.windows(2).any(|args| args == ["--state", "all"]));
                assert!(args.windows(2).any(|args| args == ["--repo", "demo/repo"]));
                Ok(
                    serde_json::json!([{"number":41,"headRefName":"lane/fixture",
                    "headRefOid":head,"isCrossRepository":false,"isDraft":true,"state":"CLOSED"}])
                    .to_string(),
                )
            },
        )
        .unwrap_err();
        assert_eq!(
            pr,
            "draft pull request differs from the accepted publication"
        );
        assert_eq!(lookups, 1);
    }
}

#[cfg(test)]
#[path = "step_runner_publication_tests.rs"]
mod publication_tests;
