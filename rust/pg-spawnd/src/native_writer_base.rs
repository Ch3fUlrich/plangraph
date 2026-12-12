//! Pins a native run's base: the pushed ref when `origin` has it, else the host repository's own.
use super::{output, Host};
use crate::native_writer::ReviewBase;

/// A merge or rebase either finished or stopped on these unmerged paths (at least one).
#[cfg(test)]
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Integrated {
    Done,
    Conflict(Vec<String>),
}

const ORIGIN_MAIN: &str = "refs/remotes/origin/main";

/// The object name of exactly `name` among `listing` lines of `<sha>\t<ref>`; prefix and
/// suffix matches of other refs are not the ref, and the ref bytes are compared as given.
fn exact_ref(listing: &str, name: &str) -> Option<String> {
    listing.split('\n').find_map(|line| {
        let (sha, found) = line.split_once('\t')?;
        (found == name).then(|| sha.to_owned())
    })
}

/// A path as text without loss: a backslash is `\\`, and each byte that is not valid UTF-8 is
/// `\xNN`, so two different paths never give the same text.
pub(super) fn lossless_path(bytes: &[u8]) -> String {
    let mut text = String::new();
    let mut rest = bytes;
    while !rest.is_empty() {
        let (valid, bad) = match std::str::from_utf8(rest) {
            Ok(valid) => (valid, 0),
            Err(e) => (
                std::str::from_utf8(&rest[..e.valid_up_to()]).unwrap_or_default(),
                e.error_len().unwrap_or(rest.len() - e.valid_up_to()),
            ),
        };
        text.push_str(&valid.replace('\\', "\\\\"));
        let end = valid.len() + bad;
        for byte in &rest[valid.len()..end] {
            text.push_str(&format!("\\x{byte:02x}"));
        }
        rest = &rest[end..];
    }
    text
}

impl Host {
    fn repo_git(&self, args: &[&str]) -> Result<String, String> {
        output(self.command("git").arg("-C").arg(&self.repo).args(args))
    }
    /// Git's own output with no trimming: a ref name may end in whitespace.
    fn repo_listing(&self, args: &[&str]) -> Result<String, String> {
        Self::listing_in(self.command("git").arg("-C").arg(&self.repo).args(args))
    }
    pub(super) fn listing_in(command: &mut std::process::Command) -> Result<String, String> {
        Self::bytes_in(command).map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
    }
    /// Git's stdout as the raw bytes, for output that carries file names.
    fn bytes_in(command: &mut std::process::Command) -> Result<Vec<u8>, String> {
        let result = command.output().map_err(|e| e.to_string())?;
        if !result.status.success() {
            return Err(format!(
                "command failed: {}",
                String::from_utf8_lossy(&result.stderr)
            ));
        }
        Ok(result.stdout)
    }
    /// Pin `base_ref` at `pin`: the pushed ref when `origin` has exactly that ref, else the
    /// host repository's own exact ref (a lane head never pushed). A ref found in neither
    /// place is refused by name; an unreachable `origin` stays an error.
    pub(super) fn pin_base(&self, pin: &str) -> Result<(), String> {
        self.repo_git(&[
            "fetch",
            "--no-write-fetch-head",
            "origin",
            "+refs/heads/main:refs/remotes/origin/main",
        ])?;
        let remote = self.repo_listing(&["ls-remote", "origin", &self.base_ref])?;
        if exact_ref(&remote, &self.base_ref).is_some() {
            return self
                .repo_git(&[
                    "fetch",
                    "--no-write-fetch-head",
                    "origin",
                    &format!("+{}:{pin}", self.base_ref),
                ])
                .map(drop);
        }
        let local = self.repo_listing(&[
            "for-each-ref",
            "--format=%(objectname)%09%(refname)",
            &self.base_ref,
        ])?;
        let sha = exact_ref(&local, &self.base_ref).ok_or_else(|| {
            format!(
                "base_ref {} exists neither on origin nor in the host repository",
                self.base_ref
            )
        })?;
        let commit = self.repo_git(&["rev-parse", "--verify", &format!("{sha}^{{commit}}")])?;
        self.repo_git(&["update-ref", pin, &commit]).map(drop)
    }

    fn review_main_pin(&self) -> String {
        format!("refs/plangraph/native/{}/review-main", self.run_id)
    }

    pub(super) fn admit_review_main(&self, base: &str) -> Result<(), String> {
        let main = self.repo_git(&["rev-parse", "--verify", ORIGIN_MAIN])?;
        self.repo_git(&["merge-base", "--is-ancestor", &main, base])
            .map_err(|_| "stale base: pushed ref does not contain origin/main".to_owned())?;
        self.repo_git(&["update-ref", &self.review_main_pin(), &main])
            .map(drop)
    }

    /// Exclude upstream work only when the recorded main falls inside the initial writer range.
    pub(super) fn clean_ledger_main<'a>(
        &self,
        record: &'a serde_json::Value,
        base: &str,
        head: &str,
    ) -> Option<&'a str> {
        let review = &record["review_base"];
        if record["resume_from"]["head"].is_string()
            || review["mode"] != "clean"
            || review["head"] != head
        {
            return None;
        }
        let main = review["main"].as_str()?;
        let canonical_commit = |sha: &str| {
            self.git(&[
                "rev-parse",
                "--verify",
                "--end-of-options",
                &format!("{sha}^{{commit}}"),
            ])
            .is_ok_and(|resolved| resolved == sha)
        };
        if ![base, main, head].into_iter().all(canonical_commit) {
            return None;
        }
        self.git(&["merge-base", "--is-ancestor", base, main])
            .ok()?;
        self.git(&["merge-base", "--is-ancestor", main, head])
            .ok()?;
        Some(main)
    }

    /// Record the main tested by merge-tree while preserving the original package range.
    pub(super) fn prepare_review_base(&self, head: &str) -> Result<ReviewBase, String> {
        let _guard = crate::writer_control::mutation_guard(&self.record_path)?;
        if self.git(&["rev-parse", "HEAD"])? != head {
            return Err(format!("worktree is not at {head}"));
        }
        self.git(&[
            "fetch",
            "--no-write-fetch-head",
            "origin",
            "+refs/heads/main:refs/remotes/origin/main",
        ])?;
        let observed_main = self.git(&["rev-parse", "--verify", ORIGIN_MAIN])?;
        let base = self.git(&["rev-parse", "--verify", &self.base_pin()])?;
        let pin = self.review_main_pin();
        let package_fork = self.unique_merge_base(&base, &observed_main)?;
        let pinned_main = match self
            .git_output(&["show-ref", "--exists", &pin])?
            .status
            .code()
        {
            Some(0) => Some(self.git(&["rev-parse", "--verify", &pin])?),
            // Saved runs predating the main pin can recover it only from an unambiguous fork.
            Some(2) => None,
            _ => return Err(format!("review base refresh refused: could not read {pin}")),
        };
        self.git(&[
            "merge-base",
            "--is-ancestor",
            pinned_main.as_deref().unwrap_or(&package_fork),
            &observed_main,
        ])
        .map_err(|e| format!("review base refresh refused: origin/main diverged: {e}"))?;
        self.git(&["merge-base", "--is-ancestor", &base, head])
            .map_err(|e| {
                format!(
                    "review base refresh refused: HEAD no longer contains the package base: {e}"
                )
            })?;

        let mut basis = ReviewBase {
            head: head.into(),
            diff_base: base.clone(),
            upstream_floor: package_fork.clone(),
            base,
            mode: "current",
            main: observed_main.clone(),
            observed_main,
            conflict_files: Vec::new(),
            already_on_main: false,
        };
        if package_fork != basis.main {
            let head_fork = self.unique_merge_base(head, &basis.main)?;
            self.probe_review_merge(&mut basis, &package_fork, &head_fork)?;
        }
        let history = crate::records::read_record_file(&self.record_path).unwrap_or_default();
        basis.diff_base = self.bound_review_delta(&basis, &history).to_owned();
        if basis.mode != "conflict" && pinned_main.as_deref() != Some(basis.main.as_str()) {
            self.git(&["update-ref", &pin, &basis.main])?;
        }
        Ok(basis)
    }

    fn bound_review_delta<'a>(
        &self,
        basis: &'a ReviewBase,
        history: &'a serde_json::Value,
    ) -> &'a str {
        let previous = &history["review"];
        let Some(previous_head) = previous["head"].as_str().filter(|sha| {
            (previous["verdict"] == "REQUEST_CHANGES"
                || (previous["verdict"] == "ACCEPT" && history["check_fix_from"] == *sha))
                && *sha != basis.head
                && sha.len() == 40
                && sha.bytes().all(|b| b.is_ascii_hexdigit())
        }) else {
            return &basis.base;
        };
        let ancestry = |ancestor: &str, descendant: &str| {
            self.git_output(&[
                "--no-replace-objects",
                "merge-base",
                "--is-ancestor",
                ancestor,
                descendant,
            ])
            .ok()
            .and_then(|output| output.status.code())
        };
        if ancestry(&basis.base, previous_head) != Some(0)
            || ancestry(previous_head, &basis.head) != Some(0)
        {
            return &basis.base;
        }
        for row in history["reviews"].as_array().into_iter().flatten() {
            let receipt = &row["head_acceptance"];
            if row["verdict"] != "ACCEPT" || receipt.is_null() {
                continue;
            }
            let Some(cap) = receipt["head"].as_str().filter(|sha| {
                row["head"] == *sha && sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit())
            }) else {
                return &basis.base;
            };
            // An accepted cap in the previous review lies outside its delta. Retain that work
            // in the review unless the recorded destination already contains the cap.
            if ancestry(cap, previous_head) != Some(1) && ancestry(cap, &basis.base) != Some(0) {
                return &basis.base;
            }
        }
        previous_head
    }

    fn git_output(&self, args: &[&str]) -> Result<std::process::Output, String> {
        self.command("git")
            .arg("-C")
            .arg(&self.cwd)
            .args(args)
            .output()
            .map_err(|e| e.to_string())
    }

    fn unique_merge_base(&self, left: &str, right: &str) -> Result<String, String> {
        let bases = self.git(&["merge-base", "--all", left, right])?;
        if bases.lines().count() != 1 {
            return Err(format!(
                "review base refresh refused: ambiguous merge base for {left} and {right}"
            ));
        }
        Ok(bases)
    }

    fn probe_review_merge(
        &self,
        basis: &mut ReviewBase,
        package_fork: &str,
        head_fork: &str,
    ) -> Result<(), String> {
        let result = self.git_output(&[
            "merge-tree",
            "--write-tree",
            "--name-only",
            "-z",
            "--no-messages",
            &basis.main,
            &basis.head,
        ])?;
        let mut fields = result.stdout.split(|byte| *byte == 0);
        let merged_tree = fields.next().unwrap_or_default();
        match result.status.code() {
            Some(0) => {
                let tree = |commit: &str| {
                    self.git(&["rev-parse", "--verify", &format!("{commit}^{{tree}}")])
                };
                basis.mode = "clean";
                // Main can already contain the package under different commit IDs. An
                // originally empty package can still carry new commits and their trailers.
                basis.already_on_main = head_fork == basis.head
                    || (merged_tree == tree(&basis.main)?.as_bytes()
                        && tree(&basis.base)? != tree(&basis.head)?);
            }
            Some(1) => {
                let files: Vec<_> = fields
                    .filter(|path| !path.is_empty())
                    .map(lossless_path)
                    .collect();
                if files.is_empty() {
                    return Err(
                        "review base refresh refused: merge-tree reported a conflict without paths"
                            .into(),
                    );
                }
                basis.mode = "conflict";
                basis.main = package_fork.into();
                basis.conflict_files = files;
            }
            _ => {
                return Err(format!(
                    "review base refresh refused: merge-tree: {}",
                    String::from_utf8_lossy(&result.stderr).trim()
                ));
            }
        }
        Ok(())
    }

    /// Replay the commits of HEAD that `onto` does not hold on `onto`. `onto` is also the upstream,
    /// so a patch `onto` already holds is found by its patch id and dropped before any replay
    /// (a replay of it next to a later edit on `onto` would otherwise conflict). A patch id
    /// ignores whitespace and the place of the change, so a drop is allowed only where a commit
    /// of `onto` makes the same change at the same place; any other skip is refused before the
    /// rebase starts.
    #[cfg(test)]
    pub(super) fn rebase(&self, onto: &str) -> Result<Integrated, String> {
        self.refuse_unproven_drops(onto)?;
        let result = self.git(&[
            "-c",
            "rerere.enabled=false",
            "rebase",
            "--no-autostash",
            "--no-update-refs",
            "--no-fork-point",
            "--rebase-merges",
            "--empty=drop",
            onto,
        ]);
        self.finish_integration(result, "rebase-merge", &["rebase", "--abort"])
    }

    #[cfg(test)]
    pub(super) fn finish_integration(
        &self,
        result: Result<String, String>,
        state: &str,
        abort: &[&str],
    ) -> Result<Integrated, String> {
        let Err(error) = result else {
            return Ok(Integrated::Done);
        };
        let path = self.git(&["rev-parse", "--path-format=absolute", "--git-path", state])?;
        if !std::path::Path::new(&path).exists() {
            return Err(error);
        }
        // The unmerged paths are read before the abort clears them; a failure without one is no conflict.
        // NUL-delimited and untrimmed, so a path git would quote or end in whitespace is exact.
        let unmerged = Self::bytes_in(self.command("git").arg("-C").arg(&self.cwd).args([
            "diff",
            "--name-only",
            "-z",
            "--diff-filter=U",
        ]));
        self.git(abort)?;
        let files: Vec<String> = unmerged?
            .split(|byte| *byte == 0)
            .filter(|path| !path.is_empty())
            .map(lossless_path)
            .collect();
        if files.is_empty() {
            return Err(error);
        }
        Ok(Integrated::Conflict(files))
    }
}
