//! Prepare an isolated native writer checkout for resolving a pinned merge.
use super::{output, worktree::Admission, Host};
use serde_json::Value;

/// Read two distinct, fully qualified source refs from a conflict-resolution card.
pub(super) fn request(card: &Value) -> Result<Option<(&str, &str)>, String> {
    let merge = &card["merge"];
    if merge.is_null() {
        return Ok(None);
    }
    let reference = |key: &str| {
        merge[key]
            .as_str()
            .filter(|name| name.starts_with("refs/heads/") || name.starts_with("refs/tags/"))
            .ok_or_else(|| format!("card.merge.{key} must name a branch or tag ref"))
    };
    let base = reference("base")?;
    let other = reference("other")?;
    if base == other {
        return Err("card.merge needs distinct base and other refs".into());
    }
    Ok(Some((base, other)))
}

impl Host {
    pub(super) fn merge_pin(&self) -> String {
        merge_pin(&self.run_id)
    }

    /// Resolve the original pin and require a completed merge before creating a fresh checkout.
    pub(super) fn saved_merge_operand(
        &self,
        source: &str,
        head: &str,
    ) -> Result<Option<String>, String> {
        if self.merge_other.is_none() {
            return Ok(None);
        }
        let pin = merge_pin(source);
        let other = self
            .repo_git(&["rev-parse", "--verify", &format!("{pin}^{{commit}}")])
            .map_err(|_| "saved merge operand is unavailable")?;
        self.repo_git(&["merge-base", "--is-ancestor", &other, head])
            .map_err(|_| "resume head does not include its saved merge operand")?;
        Ok(Some(other))
    }

    /// Fetch both admitted operands into a fresh clone and leave Git's merge index intact.
    pub(super) fn prepare_merge_clone(
        &self,
        admission: &Admission,
        base: &str,
        other: &str,
    ) -> Result<(), String> {
        let merge_pin = self.merge_pin();
        self.pin_ref_at(admission, other, &merge_pin)?;
        let main = self.repo_git(&["rev-parse", "--verify", "refs/remotes/origin/main"])?;
        let main_pin = self.review_main_pin();
        let origin = self.repo_git(&["remote", "get-url", "origin"])?;
        output(
            self.command("git")
                .args(["init", "-q", "--"])
                .arg(&self.cwd),
        )?;
        output(
            self.command("git")
                .arg("-C")
                .arg(&self.cwd)
                .args(["fetch", "--no-tags", "--no-write-fetch-head", "--"])
                .arg(&self.repo)
                .args([
                    format!("{0}:{0}", self.base_pin()),
                    format!("{merge_pin}:{merge_pin}"),
                    format!("refs/remotes/origin/main:{main_pin}"),
                ]),
        )?;
        self.git(&["remote", "add", "origin", &origin])?;
        self.git(&["update-ref", "refs/remotes/origin/main", &main])?;
        self.git(&["checkout", "--quiet", "--detach", base])?;
        let other = self.git(&["rev-parse", "--verify", &format!("{merge_pin}^{{commit}}")])?;
        let result = self.git(&["merge", "--no-commit", "--no-ff", "--no-edit", &other]);
        let merge_head = self.git(&["rev-parse", "--verify", "MERGE_HEAD"]);
        if merge_head.as_deref() == Ok(other.as_str())
            && (result.is_ok()
                || self
                    .git(&["diff", "--name-only", "--diff-filter=U"])
                    .is_ok_and(|paths| !paths.is_empty()))
        {
            return Ok(());
        }
        result.and(Err("merge did not leave a pending merge commit".into()))
    }

    /// Require publication to include the other merge operand even if a turn aborted the merge.
    pub(super) fn require_merge_resolution(&self, head: &str) -> Result<(), String> {
        if self.merge_other.is_some() {
            for pin in [self.base_pin(), self.merge_pin()] {
                let admitted =
                    self.repo_git(&["rev-parse", "--verify", &format!("{pin}^{{commit}}")])?;
                self.git(&["merge-base", "--is-ancestor", &admitted, head])
                    .map_err(|e| format!("finish the requested merge before review: {e}"))?;
            }
            let reference = format!("refs/plangraph/native/{}/merge-result", self.run_id);
            self.mirror_merge_head(head, &reference)?;
        }
        Ok(())
    }

    /// Copy the clone's exact head into the object database used by review and alpha intake.
    pub(super) fn mirror_merge_head(&self, head: &str, reference: &str) -> Result<(), String> {
        let checkout = self
            .cwd
            .to_str()
            .ok_or("merge checkout path is not UTF-8")?;
        self.repo_git(&[
            "fetch",
            "--no-tags",
            "--no-write-fetch-head",
            "--",
            checkout,
            &format!("+{head}:{reference}"),
        ])
        .map(drop)
    }
}

/// Name the repository-local pin for one merge run.
fn merge_pin(run_id: &str) -> String {
    format!("refs/plangraph/native/{run_id}/merge-other")
}
