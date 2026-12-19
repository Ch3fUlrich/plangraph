//! Reconcile native writer and batch publication on the owning host.
use super::{commands, output, Host, PublicationPurpose};
use crate::native_writer::Driver;
use pg_worker_core::run::record_io::atomic_write_private;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// Identify the admitted directory and both Git metadata roots across a resume.
fn publication_worktree(host: &Host) -> Result<Vec<Value>, String> {
    let mut dirs = crate::native_writer_sandbox::git_dirs(&host.cwd, Some(&host.tool_path))
        .map_err(|error| error.to_string())?;
    dirs.push(host.cwd.clone());
    dirs.into_iter()
        .map(|directory| {
            let path = directory
                .canonicalize()
                .map_err(|error| error.to_string())?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                let metadata = path.metadata().map_err(|error| error.to_string())?;
                Ok(json!([path, metadata.dev(), metadata.ino()]))
            }
            #[cfg(not(unix))]
            Ok(json!([path]))
        })
        .collect()
}

/// Release the hook's build reservation on every outcome, including unwind.
struct PublishLease<'a>(&'a mut Host);

/// Older records may have the admitted target only in their saved publication authority.
pub(crate) fn admitted_push_ref(record: &Value) -> Option<&str> {
    record["admitted_push_ref"]
        .as_str()
        .or_else(|| record["push_publication"]["authority"]["target"].as_str())
}

impl Drop for PublishLease<'_> {
    fn drop(&mut self) {
        self.0.end_cargo_target(false);
    }
}
impl Host {
    /// Reclaim the admitted target in the owner namespace before invoking the ordinary hooks.
    fn pre_push_cargo(&self) -> Result<(), String> {
        // Resolve the target on the owning host, outside the Codex .git masks.
        if !cfg!(test)
            || super::commands::read_record(&self.record_path)
                .is_ok_and(|record| record.get("cargo_build").is_some())
        {
            let pin = self
                .cargo_build()
                .map_err(|error| format!("cargo push preflight: {error}"))?;
            pg_worker_core::disk_runtime::pre_push_cargo(&self.cwd, &pin)
                .map_err(|error| format!("cargo push preflight: {error}"))?;
        }
        Ok(())
    }

    /// Settle an accepted publication under the caller's mutation guard.
    pub(super) fn publish_head(
        &mut self,
        head: &str,
        target: &str,
        pending: &mut super::PendingPublication,
        save: impl FnMut(&super::PendingPublication) -> Result<(), String>,
    ) -> Result<(), String> {
        self.end_cargo_target(false);
        let host = PublishLease(self);
        pending.publish(
            &host.0.cwd,
            head,
            target,
            |args| host.0.publication_git(args),
            || host.0.pre_push_cargo(),
            save,
        )
    }

    /// Publish a batch lane using the evidence stored in the original step intent.
    pub(super) fn publish_batch(
        &mut self,
        head: &str,
        repo: &str,
        authorization: Value,
        saved: Option<Value>,
        sink: &mut dyn pg_spawnd::step_runner::StageSink,
    ) -> Result<String, String> {
        let target = self
            .push_ref
            .clone()
            .ok_or("admitted batch push ref is missing")?;
        let remote = pg_worker_core::lane_repo::destination(&self.cwd, "origin")?;
        if remote.path != repo || remote.host.is_empty() {
            return Err("push repository differs from the admitted batch".into());
        }
        let repository = remote.gh_target();
        let proof = serde_json::to_vec(&authorization).map_err(|error| error.to_string())?;
        let authority = json!({"run":self.run_id, "cwd":publication_worktree(self)?, "head":head,
            "target":target, "repository":repository, "authorization":format!("{:x}", Sha256::digest(proof))});
        let mut pending = match saved {
            Some(value) if value["authority"] == authority => {
                let pending: super::PendingPublication =
                    serde_json::from_value(value["pending"].clone())
                        .map_err(|_| "invalid batch publication proof")?;
                if !pending.has_stamp_binding() {
                    return Err("batch publication proof has no stamp binding".into());
                }
                pending
            }
            Some(_) => {
                return Err("batch publication differs from the saved accepted attempt".into())
            }
            None => {
                let pending = super::PendingPublication::bind(&self.cwd, head, &target, |args| {
                    self.publication_git(args)
                })?;
                sink.publication(Some(&json!({"authority":authority, "pending":pending})))?;
                pending
            }
        };
        self.publish_head(head, &target, &mut pending, |pending| {
            sink.publication(Some(&json!({"authority":authority, "pending":pending})))?;
            Ok(())
        })?;
        Ok(repository)
    }

    /// Publish through the owning host and verify the bound draft separately for a lab run.
    pub(super) fn push_owned(
        &mut self,
        head: &str,
        purpose: PublicationPurpose,
    ) -> Result<Option<String>, String> {
        let _guard = crate::writer_control::mutation_guard(&self.record_path)?;
        let record = if self.record_path.exists() {
            commands::read_record(&self.record_path)
                .map_err(|error| format!("publication pending: {error}"))?
        } else {
            Value::Null
        };
        let Some(target) = self.push_ref.clone() else {
            if self.lab.enabled
                || admitted_push_ref(&record).is_some()
                || record["push_publication"].is_object()
                || (record["push_publication_request"]["retry"] == true
                    && record["push_publication_request"]["may_bind"] == false)
            {
                return Err("publication pending: admitted push ref is missing".into());
            }
            return Ok(None);
        };
        if admitted_push_ref(&record).is_some_and(|saved| saved != target) {
            return Err("publication pending: admitted push ref changed".into());
        }
        self.publish_native(head, &target, record, purpose)?;
        if self.lab.enabled {
            let branch = target
                .strip_prefix("refs/heads/")
                .ok_or("invalid lab lane ref")?;
            let base = self
                .base_ref
                .strip_prefix("refs/heads/")
                .ok_or("invalid lab base ref")?;
            let repository = pg_worker_core::lane_repo::destination(&self.cwd, "origin")
                .map_err(|error| format!("publication pending: draft repository: {error}"))?
                .gh_target();
            pg_spawnd::step_runner_shell::bound_draft_pr(
                branch,
                Some(head),
                Some(&repository),
                Some(base),
                &format!("Lab writer {}", self.run_id),
                "Held-out checks passed. Human review and merge required.",
                |args| {
                    output(
                        self.command(&args[0])
                            .current_dir(&self.cwd)
                            .args(&args[1..]),
                    )
                },
            )
            .map_err(|error| format!("publication pending: draft pull request: {error}"))?;
        }
        Ok(Some(target))
    }

    /// Check and persist the saved publication against its owning native run.
    fn publish_native(
        &mut self,
        head: &str,
        target: &str,
        mut record: Value,
        purpose: PublicationPurpose,
    ) -> Result<(), String> {
        let request = &record["push_publication_request"];
        let park = |error| format!("publication pending: {error}");
        if self.head().map_err(park)? != head || self.tracked_changes().map_err(park)? {
            return Err("publication pending: writer HEAD or tracked files changed".into());
        }
        let review = serde_json::to_vec(&record["review"]).map_err(|error| error.to_string())?;
        let mut authority = json!({
            "run":self.run_id, "cwd":publication_worktree(self).map_err(park)?, "session":record["session_id"],
            "head":head, "target":target, "review":format!("{:x}", Sha256::digest(review)),
            "check_fix":record["accepted_check_fix"],
        });
        if purpose == PublicationPurpose::QuotaStop {
            authority["quota_stop"] = json!(true);
        }
        let previous = &record["push_publication"];
        let mut pending = if previous["authority"] == authority {
            serde_json::from_value(previous["pending"].clone())
                .map_err(|_| "publication pending: saved intent is malformed")?
        } else {
            if (previous["authority"]["head"] == head && !previous.is_null())
                || (!request.is_null() && (request["head"] != head || request["may_bind"] != true))
            {
                return Err("publication pending: unbound or changed accepted publication".into());
            }
            let git = |args: &[&str]| self.publication_git(args);
            match purpose {
                PublicationPurpose::Accepted => {
                    super::PendingPublication::bind(&self.cwd, head, target, git)
                }
                PublicationPurpose::QuotaStop => {
                    super::PendingPublication::bind_quota(&self.cwd, head, target, git)
                }
            }
            .map_err(park)?
        };
        if purpose == PublicationPurpose::Accepted && !pending.has_stamp_binding() {
            return Err("publication pending: saved intent has no stamp binding".into());
        }
        record["admitted_push_ref"] = json!(target);
        let path = self.record_path.clone();
        let mut save = |pending: &super::PendingPublication| {
            record["push_publication"] = json!({"authority":authority, "pending":pending});
            let bytes = serde_json::to_vec(&record).map_err(|error| error.to_string())?;
            atomic_write_private(&path, &bytes)
                .map_err(|error| format!("publication intent not saved: {error}"))
        };
        save(&pending).map_err(park)?;
        self.publish_head(head, target, &mut pending, save)
    }
}
