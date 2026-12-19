//! Create a native writer checkout at its admitted base.
use super::{
    base::{exact_ref, DEFAULT_WRITER_BASE, ORIGIN_MAIN},
    context, Host,
};
#[path = "native_writer_origin.rs"]
mod origin;
use std::{
    fs, io,
    process::Command,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub(crate) const TIMEOUT: &str = "base_admission_timeout";
const WINDOW: Duration = Duration::from_secs(120);

/// A Git object error in ancestry verification is distinct from a stale base.
#[cfg(all(test, unix))]
#[test]
fn alpha_regression_ancestry_object_errors_are_not_stale_alpha() {
    let temp = tempfile::tempdir().unwrap();
    let (host, repo, _) = super::sandbox_tests::fixture_host(&temp);
    assert!(pg_worker_core::git_test_support::command(&repo)
        .args(["update-ref", ORIGIN_MAIN, "HEAD"])
        .status()
        .unwrap()
        .success());
    let result = host
        .admit_review_main(&Admission::new(None), &"a".repeat(40))
        .unwrap_err();
    assert!(result.contains("verify upstream ancestry"), "{result}");
    assert!(!result.starts_with("stale base:"), "{result}");
}

pub(super) struct Admission(Instant);

impl Admission {
    /// Bound all Git steps together and leave time for the caller to read the terminal receipt.
    pub(super) fn new(started: Option<f64>) -> Self {
        let age = started.filter(|time| time.is_finite()).map_or(0.0, |time| {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default();
            (now.as_secs_f64() - time).clamp(0.0, WINDOW.as_secs_f64())
        });
        Self(Instant::now() + WINDOW.saturating_sub(Duration::from_secs_f64(age)))
    }

    /// Reap a stalled process group before reporting which admission step exceeded the budget.
    pub(super) fn git(&self, step: &str, command: &mut Command) -> Result<String, String> {
        self.git_with_status(step, command, None)
    }

    /// Report the supplied false-ancestry diagnostic only for Git's distinct exit status 1.
    fn git_with_status(
        &self,
        step: &str,
        command: &mut Command,
        not_ancestor: Option<&str>,
    ) -> Result<String, String> {
        let remaining = self.0.saturating_duration_since(Instant::now());
        let expired = || format!("{TIMEOUT}: {step}");
        if remaining.is_zero() {
            return Err(expired());
        }
        let result =
            pg_worker_core::host_command::capture(command, remaining).map_err(|error| {
                if error.kind() == io::ErrorKind::TimedOut {
                    expired()
                } else {
                    format!("{step}: {error}")
                }
            })?;
        if !result.status.success() {
            if let Some(message) = not_ancestor.filter(|_| result.status.code() == Some(1)) {
                return Err(message.to_owned());
            }
            return Err(format!(
                "command failed ({step}): {}",
                String::from_utf8_lossy(&result.stderr).trim_end()
            ));
        }
        Ok(String::from_utf8_lossy(&result.stdout).into_owned())
    }
}

/// Only a moving alpha release line can become admissible after the next timer tick.
fn wait_for_alpha<T>(
    source: &str,
    mut try_base: impl FnMut() -> Result<T, String>,
    mut retry: impl FnMut() -> Result<bool, String>,
) -> Result<T, String> {
    loop {
        match try_base() {
            Err(reason)
                if matches!(source, "refs/heads/alpha" | "refs/heads/alpha-good")
                    && reason.starts_with("stale base:") =>
            {
                if !retry()? {
                    return Err(
                        "alpha_sync_timeout: waiting for origin alpha to contain main".into(),
                    );
                }
            }
            result => return result,
        }
    }
}

impl Host {
    /// Preserve raw ref listings and share the same deadline across admission commands.
    pub(super) fn admission_git(
        &self,
        admission: &Admission,
        step: &str,
        args: &[&str],
    ) -> Result<String, String> {
        admission.git(
            step,
            self.command("git").arg("-C").arg(&self.repo).args(args),
        )
    }
    /// Pin `base_ref` at `pin`: the pushed ref when `origin` has exactly that ref, else the
    /// host repository's own exact ref (a lane head never pushed). A ref found in neither
    /// place is refused by name; an unreachable `origin` stays an error.
    pub(super) fn pin_base(&self, admission: &Admission, pin: &str) -> Result<(), String> {
        self.refresh_main(admission)?;
        self.pin_ref_at(admission, &self.base_ref, pin)
    }

    /// Resolve the same exact branch or tag for either operand of an admitted merge.
    pub(super) fn pin_ref_at(
        &self,
        admission: &Admission,
        source: &str,
        pin: &str,
    ) -> Result<(), String> {
        self.admission_git(
            admission,
            "validate source ref",
            &["check-ref-format", source],
        )?;
        let remote = self.admission_git(
            admission,
            "look up base on origin",
            &["ls-remote", "origin", source],
        )?;
        if let Some(remote_sha) = exact_ref(&remote, source) {
            if source == DEFAULT_WRITER_BASE {
                if let Ok(local_sha) = self.admission_git(
                    admission,
                    "resolve local alpha",
                    &["rev-parse", "--verify", DEFAULT_WRITER_BASE],
                ) {
                    if local_sha.trim_end() != remote_sha {
                        eprintln!(
                            "writer base: local alpha {} differs from origin/alpha {remote_sha}",
                            local_sha.trim_end()
                        );
                    }
                }
            }
            return self
                .admission_git(
                    admission,
                    "fetch base from origin",
                    &[
                        "fetch",
                        "--no-write-fetch-head",
                        "origin",
                        &format!("+{}:{pin}", source),
                    ],
                )
                .map(drop);
        }
        if source == DEFAULT_WRITER_BASE {
            return Err("writer base: origin/alpha is unavailable".into());
        }
        let local = self.admission_git(
            admission,
            "look up local base",
            &[
                "for-each-ref",
                "--format=%(objectname)%09%(refname)",
                source,
            ],
        )?;
        let sha = exact_ref(&local, source).ok_or_else(|| {
            format!(
                "base_ref {} exists neither on origin nor in the host repository",
                source
            )
        })?;
        let commit = self.admission_git(
            admission,
            "resolve local base",
            &["rev-parse", "--verify", &format!("{sha}^{{commit}}")],
        )?;
        self.admission_git(
            admission,
            "pin local base",
            &["update-ref", pin, commit.trim_end()],
        )
        .map(drop)
    }

    /// Pin the upstream commit after proving the admitted base contains it.
    pub(super) fn admit_review_main(
        &self,
        admission: &Admission,
        base: &str,
    ) -> Result<(), String> {
        let main = self.admission_git(
            admission,
            "resolve origin/main",
            &["rev-parse", "--verify", ORIGIN_MAIN],
        )?;
        let main = main.trim_end();
        admission.git_with_status(
            "verify upstream ancestry",
            self.command("git").arg("-C").arg(&self.repo).args([
                "merge-base",
                "--is-ancestor",
                main,
                base,
            ]),
            Some("stale base: pushed ref does not contain origin/main"),
        )?;
        self.admission_git(
            admission,
            "pin review main",
            &["update-ref", &self.review_main_pin(), main],
        )
        .map(drop)
    }

    /// Pin the admitted base and register its linked checkout before returning the base SHA.
    pub(super) fn prepare_at(&self, expected: Option<&str>) -> Result<String, String> {
        let started = super::commands::read_record(&self.record_path)
            .ok()
            .filter(|record| record["base_admitted"] != true && record["resume_number"].is_null())
            .and_then(|record| record["started"].as_f64());
        let admission = Admission::new(started);
        if !self.base_ref.starts_with("refs/heads/") && !self.base_ref.starts_with("refs/tags/") {
            return Err("base_ref must name a refs/heads/ or refs/tags/ ref".into());
        }
        self.admission_git(
            &admission,
            "validate base ref",
            &["check-ref-format", &self.base_ref],
        )?;
        // Pin the base in a per-run namespace: parallel fetches cannot change this base.
        let pin = self.base_pin();
        let cutoff = admission.0;
        let source = if expected.is_none() {
            &self.base_ref
        } else {
            ""
        };
        let base = wait_for_alpha(
            source,
            || {
                self.pin_base(&admission, &pin)?;
                let base = self.admission_git(
                    &admission,
                    "resolve pinned base",
                    &["rev-parse", &format!("{pin}^{{commit}}")],
                )?;
                if self.merge_other.is_none() {
                    self.admit_review_main(&admission, base.trim_end())?;
                }
                Ok(base)
            },
            || {
                if Instant::now() >= cutoff {
                    return Ok(false);
                }
                drop(crate::writer_control::mutation_guard(&self.record_path)?);
                std::thread::sleep(
                    Duration::from_secs(5).min(cutoff.saturating_duration_since(Instant::now())),
                );
                Ok(true)
            },
        )?;
        let base = base.trim_end();
        if expected.is_some_and(|expected| expected != base) {
            return Err("native worktree base differs from the admitted batch base".into());
        }
        if let Some(other) = &self.merge_other {
            self.prepare_merge_clone(&admission, base, other)?;
            self.prepare_reviews_directory()?;
        } else {
            self.create_checkout_with(&admission, base)?;
        }
        Ok(base.to_owned())
    }

    /// Register a detached checkout at the given commit, including recovery after cleanup.
    pub(super) fn create_checkout(&self, base: &str) -> Result<(), String> {
        self.create_checkout_with(&Admission::new(None), base)
    }

    /// Register the worktree within the admission deadline.
    fn create_checkout_with(&self, admission: &Admission, base: &str) -> Result<(), String> {
        fs::create_dir_all(self.cwd.parent().ok_or("worktree parent missing")?)
            .map_err(|e| e.to_string())?;
        {
            let _creation =
                pg_worker_core::worktree::mutation_lock(&self.repo).map_err(|e| e.to_string())?;
            pg_worker_core::work_copies::create(
                &self.repo,
                &self.cwd,
                pg_worker_core::work_copies::Owner {
                    kind: pg_worker_core::work_disks::CheckoutKind::Runs,
                    run_id: Some(&self.run_id),
                    item_keys: &context::item_keys(&self.brief),
                },
                || {
                    admission
                        .git(
                            "create writer worktree",
                            self.command("git")
                                .arg("-C")
                                .arg(&self.repo)
                                .args(["worktree", "add", "--detach", "--"])
                                .arg(&self.cwd)
                                .arg(base),
                        )
                        .map_err(std::io::Error::other)
                },
            )
            .map_err(|error| error.to_string())?;
        }
        self.prepare_reviews_directory()?;
        Ok(())
    }
}

/// A writer on the moving alpha line retries, while an explicitly stale lane fails immediately.
#[test]
fn native_writer_base_waits_for_alpha_sync() {
    let mut attempts = 0;
    let result = wait_for_alpha(
        "refs/heads/alpha",
        || {
            attempts += 1;
            if attempts == 1 {
                Err("stale base: pushed ref does not contain origin/main".into())
            } else {
                Ok("updated alpha")
            }
        },
        || Ok(true),
    );
    assert_eq!(result.unwrap(), "updated alpha");
    assert_eq!(attempts, 2);
    assert!(wait_for_alpha::<()>(
        "refs/heads/lane/stale",
        || Err("stale base: pushed ref does not contain origin/main".into()),
        || panic!("other refs do not wait")
    )
    .unwrap_err()
    .starts_with("stale base:"));
}
