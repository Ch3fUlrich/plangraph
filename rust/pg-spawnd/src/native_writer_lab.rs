use super::Host;
use pg_worker_core::{
    host_command,
    lab_profile::Lab,
    sandbox_env,
    scope::{self, Jail, ScopeLimits},
};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

impl Host {
    /// Verify the profile on the target host before any harness launch or resume.
    pub(super) fn configure_lab(&mut self, card: &Value) -> Result<(), String> {
        self.lab = Lab::load()?;
        if card["lab_required"] == true && !self.lab.enabled {
            return Err("lab writer refused: target host lab profile is disabled".into());
        }
        if !self.lab.enabled {
            return Ok(());
        }
        self.lab.jail()?;
        if !card["review_leg"].is_null() && self.lab.private(Some(&self.repo)) {
            return Err("private lab writers use the non-training review route".into());
        }
        let gate = self.lab_gate()?;
        let repo = self.repo.canonicalize().map_err(|e| e.to_string())?;
        if gate.starts_with(&repo) || gate.starts_with(self.cwd.as_path()) {
            return Err("lab heldout_gate must be outside the writer checkout".into());
        }
        if !self.base_ref.starts_with("refs/heads/") {
            return Err("lab writer requires a branch as the pull request base".into());
        }
        match &self.push_ref {
            Some(target) if !target.starts_with("refs/heads/lane/") => {
                return Err(
                    "lab writer may only publish a lane branch for a draft pull request".into(),
                );
            }
            Some(_) => {}
            None => self.push_ref = Some(format!("refs/heads/lane/{}", self.run_id)),
        }
        crate::lab::guard_prompt_with(&self.lab, card, &crate::prompt::repos())
            .map_err(|error| error.into_error_data().message.into_owned())
    }

    /// Use the worker's Landlock and scope wrapper, with credentials from a dedicated Codex home.
    pub(super) fn lab_writer_command(
        &self,
        mut command: Command,
        mut roots: Vec<PathBuf>,
        directory: &Path,
        cargo_target: &Path,
    ) -> Result<Command, String> {
        let jail = self.lab.jail()?;
        let tmp = directory.join("lab-tmp");
        let home = directory.join("lab-home");
        fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
        fs::create_dir_all(&home).map_err(|e| e.to_string())?;
        let codex_home = self
            .lab
            .writer_home
            .as_deref()
            .unwrap_or(&home)
            .canonicalize()
            .map_err(|_| "lab writer_home is unavailable")?;
        if !codex_home.is_dir() || codex_home.parent().is_none() {
            return Err("lab writer_home must be a dedicated directory".into());
        }
        let program = Path::new(command.get_program());
        let binary = if program.components().count() == 1 {
            std::env::split_paths(&self.tool_path)
                .map(|directory| directory.join(program))
                .find(|binary| binary.is_file())
                .ok_or("lab writer executable is missing from the admitted PATH")?
        } else {
            program.to_owned()
        };
        let mut ro = scope::system_ro();
        ro.extend(
            scope::binary_ro(binary.to_str().ok_or("invalid lab writer executable")?)
                .map_err(|e| e.to_string())?,
        );
        let git_dirs = crate::native_writer_sandbox::git_dirs(&self.cwd, Some(&self.tool_path))
            .map_err(|e| e.to_string())?;
        let common = &git_dirs[0];
        roots.retain(|root| root != directory && root != common);
        ro.push(common.clone());
        roots.push(common.join("objects"));
        roots.extend([
            self.cwd.clone(),
            tmp.clone(),
            home.clone(),
            codex_home.clone(),
            "/dev/null".into(),
        ]);
        roots.retain(|path| path.exists());
        if let Some(gate) = &self.lab.heldout_gate {
            let gate = gate
                .canonicalize()
                .map_err(|_| "lab heldout_gate is unavailable")?;
            if roots
                .iter()
                .chain(&ro)
                .any(|root| root.canonicalize().is_ok_and(|root| gate.starts_with(root)))
            {
                return Err("lab heldout_gate must be outside the writer's readable roots".into());
            }
        }
        command
            .env_clear()
            .env("PATH", &self.tool_path)
            .env("HOME", &home)
            .env("CODEX_HOME", codex_home)
            .env("TMPDIR", tmp)
            .env("PLANGRAPH_CARGO_TARGET_DIR", cargo_target)
            .env("CARGO_TARGET_DIR", cargo_target)
            .env("CARGO_BUILD_BUILD_DIR", cargo_target)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "plangraph lab writer")
            .env("GIT_AUTHOR_EMAIL", "lab-writer@example.invalid")
            .env("GIT_COMMITTER_NAME", "plangraph lab writer")
            .env("GIT_COMMITTER_EMAIL", "lab-writer@example.invalid");
        Ok(scope::wrap(
            command,
            &ScopeLimits::default(),
            &Jail {
                bin: &jail,
                rw: roots,
                ro,
            },
        ))
    }

    /// Audit the changed paths of a native review and add the planner privacy tag before placement.
    pub(super) fn lab_review_card(
        &self,
        card: &mut Value,
        base: &str,
        head: &str,
    ) -> Result<(), String> {
        use pg_worker_core::{hosts::RepoEntry, workspace::DiffRef};
        let entry = RepoEntry {
            root: self.repo.to_str().ok_or("non-UTF-8 lab repository")?.into(),
            live_dir: None,
            health_checks: None,
            worktrees_root: String::new(),
            remote: String::new(),
            python: None,
            import_roots: Vec::new(),
            cache_env: Default::default(),
        };
        let diff = DiffRef {
            repo_id: "lab-review".into(),
            base_sha: base.into(),
            head_sha: head.into(),
            paths: None,
        };
        crate::lab::guard_diff(&self.lab, &entry, &diff)
            .map_err(|error| error.into_error_data().message.into_owned())?;
        crate::lab::protect_card(card, &self.lab)
            .map_err(|error| error.into_error_data().message.into_owned())
    }

    /// Resolve the trusted executable that supplies the held-out check.
    fn lab_gate(&self) -> Result<PathBuf, String> {
        self.lab
            .heldout_gate
            .as_deref()
            .filter(|gate| gate.is_absolute())
            .and_then(|gate| gate.canonicalize().ok())
            .filter(|gate| gate.is_file())
            .ok_or_else(|| "lab profile requires an absolute executable heldout_gate".into())
    }

    /// Run held-out evidence in its own jail and keep check output outside the writer's prompt.
    pub(super) fn run_lab_gate(&self) -> Result<(), String> {
        let gate = self.lab_gate()?;
        let jail = self.lab.jail()?;
        let home = tempfile::tempdir().map_err(|e| e.to_string())?;
        let mut command = Command::new(&gate);
        command.current_dir(&self.cwd);
        sandbox_env::confine_check(&mut command, home.path());
        command.env("TMPDIR", home.path());
        let mut ro = scope::system_ro();
        ro.push(gate);
        let mut command = scope::wrap(
            command,
            &ScopeLimits::default(),
            &Jail {
                bin: &jail,
                rw: vec![self.cwd.clone(), home.path().to_owned(), "/dev/null".into()],
                ro,
            },
        );
        host_command::output(&mut command, Duration::from_secs(120))
            .map_err(|_| "lab held-out gate failed".to_owned())?;
        Ok(())
    }
}
