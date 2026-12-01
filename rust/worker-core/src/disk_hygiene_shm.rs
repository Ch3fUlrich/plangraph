//! Ownership evidence and discovery for pytest's tmpfs scratch.
use super::*;

impl Layout<'_> {
    /// Run dirs `pg<pid>-*` that pytest made in the shm root, whose pid no longer runs.
    pub(super) fn shm_runs(
        &self,
        found: &mut Vec<Candidate>,
        sweep: &mut Vec<usize>,
        now: SystemTime,
        permit: &mut impl FnMut() -> bool,
    ) -> io::Result<()> {
        let Some(root) = self.shm.and_then(|root| root.canonicalize().ok()) else {
            return Ok(());
        };
        let Ok(entries) = fs::read_dir(&root) else {
            return Ok(());
        };
        for entry in entries.flatten() {
            if !permit() {
                break;
            }
            let pid = entry.file_name().to_str().and_then(|name| {
                let (pid, rest) = name.strip_prefix("pg")?.split_once('-')?;
                let pid: libc::pid_t = pid.parse().ok().filter(|pid| *pid > 0)?;
                (!rest.is_empty()).then_some(pid)
            });
            let Some(pid) = pid else {
                continue;
            };
            // SAFETY: signal 0 only checks that the pid exists.
            let dead = unsafe { libc::kill(pid, 0) } != 0
                && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
            if !dead || !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let path = entry.path();
            if !pytest_run(&path, &mut *permit) {
                continue;
            }
            let mut item = Candidate::new(path, root.clone(), now - IDLE_SCRATCH)?;
            item.lease_root = root.join("pg-hygiene");
            item.fixtures = true;
            sweep.push(found.len());
            found.push(item);
        }
        Ok(())
    }
}

/// pytest's default tmp_path factory writes pytest-of-<user>/pytest-current as a
/// symlink to an owned, numbered base directory in the same parent.
pub(super) fn pytest_run(path: &Path, mut permit: impl FnMut() -> bool) -> bool {
    let Ok(run) = path.symlink_metadata() else {
        return false;
    };
    if !run.is_dir() {
        return false;
    }
    let owned_dir = |path: &Path| {
        path.symlink_metadata()
            .is_ok_and(|meta| meta.is_dir() && meta.uid() == run.uid())
    };
    let Ok(entries) = fs::read_dir(path) else {
        return false;
    };
    entries.take_while(|_| permit()).flatten().any(|entry| {
        let name = entry.file_name();
        if !name.to_str().is_some_and(|name| {
            name.strip_prefix("pytest-of-")
                .is_some_and(|user| !user.is_empty())
        }) {
            return false;
        }
        let user_dir = entry.path();
        if !owned_dir(&user_dir) {
            return false;
        }
        let marker = user_dir.join("pytest-current");
        if !marker
            .symlink_metadata()
            .is_ok_and(|meta| meta.uid() == run.uid())
        {
            return false;
        }
        let Ok(link) = fs::read_link(marker) else {
            return false;
        };
        let name = if link.is_absolute() {
            let Ok(name) = link.strip_prefix(&user_dir) else {
                return false;
            };
            name
        } else {
            &link
        };
        name.parent() == Some(Path::new(""))
            && name.to_str().is_some_and(|name| {
                name.strip_prefix("pytest-")
                    .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            })
            && owned_dir(&user_dir.join(name))
    })
}
