//! Shared cache paths and the host_ready.py cargo_lease contract.
#[cfg(unix)]
use std::fs::OpenOptions;
use std::{
    env,
    ffi::OsStr,
    fs::File,
    io,
    path::{Path, PathBuf},
};

pub fn shared_cache_roots() -> io::Result<Vec<PathBuf>> {
    let home =
        env::var_os("HOME").ok_or_else(|| io::Error::other("HOME required for shared caches"))?;
    cache_roots(
        env::var_os("PLANGRAPH_CARGO_TARGET_DIR").as_deref(),
        Path::new(&home),
        &env::current_dir()?,
    )
}

/// `path` and every root are resolved through their existing ancestors (a target that does not
/// exist yet still has its symlinked `TMPDIR` followed), the same way the Python placement
/// resolves them, so seat and hygiene agree on the pool.
pub fn under_roots(path: &Path, roots: &[&Path]) -> bool {
    let resolve = |path: &Path| {
        crate::workspace_launch::resolved(path).unwrap_or_else(|_| path.to_path_buf())
    };
    let resolved = resolve(path);
    roots.iter().any(|root| resolved.starts_with(resolve(root)))
}

#[cfg(target_os = "linux")]
use {crate::cargo_build_target::Placement, std::os::unix::fs::OpenOptionsExt};

#[cfg(target_os = "linux")]
pub struct BuildMount {
    pin: Placement,
    root: File,
}

#[cfg(target_os = "linux")]
impl BuildMount {
    pub fn open(pin: &Placement) -> io::Result<Option<Self>> {
        pin.revalidate()?;
        let Some(mount) = &pin.mount else {
            return Ok(None);
        };
        let root = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(mount)
            .map_err(|_| pin.lost_mount())?;
        let (device, inode) = crate::disk_hygiene::file_identity(&root.metadata()?);
        if (Some(device), Some(inode)) != (pin.device, pin.inode) {
            return Err(pin.lost_mount());
        }
        Ok(Some(Self {
            pin: pin.clone(),
            root,
        }))
    }
    pub fn revalidate(&self) -> io::Result<()> {
        self.pin.revalidate()
    }

    pub fn directory(&self, path: &Path) -> io::Result<File> {
        self.pin.revalidate()?;
        let relative = path
            .strip_prefix(self.pin.mount.as_ref().unwrap())
            .map_err(io::Error::other)?;
        let mut dir = self.root.try_clone()?;
        for component in relative.components() {
            let std::path::Component::Normal(part) = component else {
                return Err(self.pin.lost_mount());
            };
            dir = crate::disk_runtime::create_dir_at(&dir, part)?;
            if Some(crate::disk_hygiene::file_identity(&dir.metadata()?).0) != self.pin.device {
                return Err(self.pin.lost_mount());
            }
        }
        Ok(dir)
    }
    pub fn writer_lease(&self) -> io::Result<CacheLease> {
        let target = &self.pin.primary;
        let parent = self.directory(target.parent().unwrap())?;
        self.directory(target)?;
        let anchored = crate::disk_runtime::fd_path(&parent).join(target.file_name().unwrap());
        try_mounted_lease(&anchored, false)?.ok_or_else(writer_busy)
    }
}

#[cfg(target_os = "linux")]
pub fn build_writer_lease(
    pin: &Placement,
    target: &Path,
) -> io::Result<(Option<BuildMount>, CacheLease)> {
    let mount = BuildMount::open(pin)?;
    let lease = mount
        .as_ref()
        .map_or_else(|| writer_lease(target), BuildMount::writer_lease)?;
    Ok((mount, lease))
}

/// The shared target review seats use in place of one configured under the system temp
/// directory, which no cap or trim would cover: `<home>/.cache/plangraph/cargo-target`.
pub fn review_fallback_primary(primary: &Path, home: &Path) -> Option<PathBuf> {
    let roots = [
        Path::new("/tmp"),
        Path::new("/var/tmp"),
        env::temp_dir().as_path(),
    ]
    .map(Path::to_path_buf);
    review_fallback_primary_in(primary, home, &roots)
}

/// As `review_fallback_primary` with explicit temp roots. The classified path is the review
/// pool (`<target>-pool`), the directory the seats' slots are made in, as the Python placement
/// classifies it: a `TMPDIR` that is the pool itself counts, a target beside it does not.
pub fn review_fallback_primary_in(
    primary: &Path,
    home: &Path,
    roots: &[PathBuf],
) -> Option<PathBuf> {
    let pool = crate::cargo_pool::pool_root(primary).ok()?;
    let roots: Vec<&Path> = roots.iter().map(PathBuf::as_path).collect();
    under_roots(&pool, &roots).then(|| default_shared_target(home))
}

/// Check the actual child setting against the host's configured writer target.
pub fn require_writer_target(
    checkout: &Path,
    value: Option<&OsStr>,
    primary: &Path,
) -> io::Result<PathBuf> {
    let refuse = |reason: &str| io::Error::other(format!("CARGO_TARGET_DIR: {reason}"));
    let value = value
        .filter(|value| !value.is_empty())
        .ok_or_else(|| refuse("writer requires an explicit shared target"))?;
    let actual = crate::workspace_launch::resolved(Path::new(value))
        .map_err(|_| refuse("expected an absolute, resolvable shared target"))?;
    let configured = crate::workspace_launch::resolved(primary)
        .map_err(|_| refuse("configured shared target cannot be resolved"))?;
    let cwd = checkout.canonicalize()?;
    let checkout = cwd
        .ancestors()
        .find(|path| path.join(".git").exists())
        .unwrap_or(&cwd);
    if actual.starts_with(checkout) || checkout.starts_with(&actual) {
        return Err(refuse("the writer target overlaps the checkout"));
    }
    if actual != configured || (actual.exists() && !actual.is_dir()) {
        return Err(refuse(
            "writer target must match the configured shared directory",
        ));
    }
    Ok(actual)
}

/// The shared target of a host: `configured` (`PLANGRAPH_CARGO_TARGET_DIR`, `~` and relative paths
/// expanded against `home` and `cwd`) or the default. The one resolver every launcher uses.
pub fn shared_target_from(
    configured: Option<&OsStr>,
    home: &Path,
    cwd: &Path,
) -> io::Result<PathBuf> {
    Ok(cache_roots(configured, home, cwd)?.remove(0))
}

/// The original user-cache target and the fallback when no target is configured.
pub(crate) fn default_shared_target(home: &Path) -> PathBuf {
    home.join(".cache/plangraph/cargo-target")
}

fn cache_roots(configured: Option<&OsStr>, home: &Path, cwd: &Path) -> io::Result<Vec<PathBuf>> {
    let mut target = configured.map_or_else(|| default_shared_target(home), PathBuf::from);
    if let Some(first) = configured.and_then(|path| Path::new(path).components().next()) {
        let configured = target.as_path();
        let first = first.as_os_str();
        if first == "~" {
            target = home.join(configured.strip_prefix(first).unwrap());
        } else if let Some(user) = first.to_str().and_then(|s| s.strip_prefix('~')) {
            target = user_home(user)?.join(configured.strip_prefix(first).unwrap());
        }
    }
    if !target.is_absolute() {
        target = cwd.join(target);
    }
    // Path.absolute() in Python preserves '..' and does not resolve symlinks.
    let plan_order = home.join(".cache/pg-target-po");
    let mut roots = vec![target];
    if roots[0] != plan_order {
        roots.push(plan_order);
    }
    Ok(roots)
}

#[cfg(unix)]
fn user_home(user: &str) -> io::Result<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::CString::new(user)?;
    let mut buffer = vec![0u8; 16384];
    loop {
        let mut pwd = std::mem::MaybeUninit::<libc::passwd>::uninit();
        let mut found = std::ptr::null_mut();
        // SAFETY: all pointers reference writable storage for the supplied sizes;
        // the returned fields remain valid while buffer is alive.
        let result = unsafe {
            libc::getpwnam_r(
                name.as_ptr(),
                pwd.as_mut_ptr(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                &mut found,
            )
        };
        if result == libc::ERANGE {
            buffer.resize(buffer.len() * 2, 0);
            continue;
        }
        if result != 0 {
            return Err(io::Error::from_raw_os_error(result));
        }
        if found.is_null() {
            return Err(io::Error::other("cannot resolve home directory"));
        }
        // SAFETY: a successful lookup initialized pwd and its NUL-terminated directory.
        let directory = unsafe { std::ffi::CStr::from_ptr(pwd.assume_init().pw_dir) };
        return Ok(PathBuf::from(OsStr::from_bytes(directory.to_bytes())));
    }
}
#[cfg(not(unix))]
fn user_home(_: &str) -> io::Result<PathBuf> {
    Err(io::Error::other("named home expansion requires Unix"))
}

#[cfg(unix)]
#[derive(Debug)]
pub struct CacheLease(File);
#[cfg(unix)]
impl CacheLease {
    /// Lock an already opened file without waiting.
    pub(crate) fn try_exclusive_file(file: File) -> io::Result<Option<Self>> {
        try_lock_file(file, libc::LOCK_EX)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn file(&self) -> &File {
        &self.0
    }
}

#[cfg(unix)]
impl Drop for CacheLease {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        // Closing alone leaves the flock held if a concurrent fork inherited
        // this open file description before exec. End the reclaim lease now.
        // SAFETY: self owns the descriptor and reclaim has finished.
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}
#[cfg(unix)]
pub type ExclusiveLease = CacheLease;
#[cfg(not(unix))]
pub type ExclusiveLease = File;
#[cfg(windows)]
#[path = "cargo_cache_windows.rs"]
mod windows;
#[cfg(windows)]
pub use windows::{try_exclusive_lease, try_shared_lease};

/// Nonblocking exclusive flock on <target>.plangraph-lock, also used by Python.
/// Keep the returned guard alive for the entire reclaim; never unlink the lock.
#[cfg(unix)]
pub fn try_exclusive_lease(target: &Path) -> io::Result<Option<ExclusiveLease>> {
    try_lease(target, libc::LOCK_EX, false)
}

/// Nonblocking shared flock on the same lock file: held by every user of the target, refused
/// only while reclaim holds the exclusive one.
#[cfg(unix)]
pub fn try_shared_lease(target: &Path) -> io::Result<Option<ExclusiveLease>> {
    try_lease(target, libc::LOCK_SH, false)
}

/// Remove an attempt-owned target after supervision has stopped its processes. The target must
/// still be the original directory within the run boundary. A held cache lease keeps it intact.
#[cfg(unix)]
pub fn reclaim_finished_review_target(
    boundary: &Path,
    target: &Path,
    original: &std::fs::Metadata,
) -> io::Result<bool> {
    reclaim_finished_review_target_for(boundary, target, original, None, None)
}

/// Reclaim a review target with the review's recorded repository and state root.
#[cfg(unix)]
pub fn reclaim_finished_review_target_for(
    boundary: &Path,
    target: &Path,
    original: &std::fs::Metadata,
    repo: Option<&Path>,
    state: Option<&Path>,
) -> io::Result<bool> {
    match target.canonicalize() {
        Ok(path) if path == target && path != boundary && path.starts_with(boundary) => (),
        Ok(_) => return Ok(false),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(true),
        Err(error) => return Err(error),
    }
    let Some(_lease) = try_exclusive_lease(target)? else {
        return Ok(false);
    };
    crate::cargo_pool_trim::remove_guarded_if(
        boundary,
        target,
        true,
        (repo, state, "finished-review-cargo-target"),
        |path| crate::cargo_pool_trim::original_target_is_idle(path, original),
    )
}

/// Guard a writer from start through child exit using the same lease as preflight.
#[cfg(target_os = "linux")]
pub fn writer_lease(target: &Path) -> io::Result<CacheLease> {
    let parent = target
        .parent()
        .ok_or_else(|| io::Error::other("cache root needs a parent"))?;
    std::fs::create_dir_all(parent)?;
    try_lease(target, libc::LOCK_SH, false)?.ok_or_else(writer_busy)
}

#[cfg(target_os = "linux")]
fn writer_busy() -> io::Error {
    io::Error::new(
        io::ErrorKind::WouldBlock,
        "CARGO_TARGET_DIR: shared cache is being reclaimed",
    )
}

#[cfg(target_os = "linux")]
pub(crate) fn try_mounted_lease(target: &Path, exclusive: bool) -> io::Result<Option<CacheLease>> {
    let mode = if exclusive {
        libc::LOCK_EX
    } else {
        libc::LOCK_SH
    };
    try_lease(target, mode, true)
}

/// Resolve the lease filename shared with the Cargo cache's other callers.
pub fn lease_lock_path(target: &Path) -> io::Result<PathBuf> {
    let mut name = target
        .components()
        .next_back()
        .map(|c| c.as_os_str())
        .filter(|name| *name != std::ffi::OsStr::new("/"))
        .ok_or_else(|| io::Error::other("cache root needs a name"))?
        .to_os_string();
    name.push(".plangraph-lock");
    let parent = target
        .parent()
        .ok_or_else(|| io::Error::other("cache root needs a parent"))?;
    Ok(parent.join(name))
}

#[cfg(unix)]
fn try_lease(
    target: &Path,
    mode: libc::c_int,
    #[allow(unused_variables)] mounted: bool,
) -> io::Result<Option<CacheLease>> {
    let path = lease_lock_path(target)?;
    #[cfg(target_os = "linux")]
    let parent = path.parent().expect("lease path has a parent");
    let mut options = OpenOptions::new();
    options.read(true).append(true).create(true);
    #[cfg(target_os = "linux")]
    if mounted {
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let lease = options.open(&path)?;
    #[cfg(target_os = "linux")]
    if mounted {
        let metadata = lease.metadata()?;
        if !metadata.is_file()
            || crate::disk_hygiene::file_identity(&metadata).0
                != crate::disk_hygiene::file_identity(&parent.metadata()?).0
        {
            return Err(io::Error::other("unsafe build cache lock"));
        }
    }
    try_lock_file(lease, mode)
}

#[cfg(unix)]
fn try_lock_file(lease: File, mode: libc::c_int) -> io::Result<Option<CacheLease>> {
    use std::os::fd::AsRawFd;
    // SAFETY: lease owns a valid descriptor; flock does not retain pointers.
    if unsafe { libc::flock(lease.as_raw_fd(), mode | libc::LOCK_NB) } == 0 {
        return Ok(Some(CacheLease(lease)));
    }
    let error = io::Error::last_os_error();
    if error.kind() == io::ErrorKind::WouldBlock {
        Ok(None)
    } else {
        Err(error)
    }
}
#[cfg(not(any(unix, windows)))]
pub fn try_exclusive_lease(_: &Path) -> io::Result<Option<ExclusiveLease>> {
    Err(io::Error::other("disk hygiene requires a Unix host"))
}
#[cfg(not(any(unix, windows)))]
pub fn try_shared_lease(_: &Path) -> io::Result<Option<ExclusiveLease>> {
    Err(io::Error::other("cargo pool leases require a Unix host"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[cfg(target_os = "linux")]
    fn completed_review_target_preserves_a_lease_and_refuses_mounts() {
        use crate::reap_journal::with_inventory;
        let fixture =
            crate::run::record_io::private_temp_dir(&env::temp_dir(), "review-test-", "").unwrap();
        let run = fixture.path().canonicalize().unwrap();
        let state = run.join("state");
        let target = run.join("cargo-target");
        let mount = target.join("nested");
        std::fs::create_dir_all(&mount).unwrap();
        let payload = mount.join("keep");
        std::fs::write(&payload, "fixture").unwrap();
        let original = target.symlink_metadata().unwrap();
        let reclaim = || {
            crate::disk_runtime::test_support::with_current_process(|| {
                reclaim_finished_review_target_for(&run, &target, &original, None, Some(&state))
            })
        };

        let lease = try_shared_lease(&target).unwrap().unwrap();
        assert!(!reclaim().unwrap());
        drop(lease);
        with_inventory(Some(vec![mount]), || {
            assert!(reclaim().unwrap_err().to_string().contains("mount inside"));
        });
        with_inventory(None, || {
            assert!(reclaim().unwrap_err().to_string().contains("unreadable"));
        });
        assert_eq!(std::fs::read_to_string(&payload).unwrap(), "fixture");
        let open_file = File::open(&payload).unwrap();
        assert!(!reclaim().unwrap());
        assert!(payload.exists());
        drop(open_file);
        assert!(!state.join("cleanup.ndjson").exists());
        assert!(reclaim().unwrap());
        assert!(!target.exists());
        assert!(run.join("cargo-target.plangraph-lock").exists());
        let journal = std::fs::read_to_string(state.join("cleanup.ndjson")).unwrap();
        assert!(journal.contains("\"event\":\"removed\""));
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn writer_lease_allows_another_writer_and_protects_from_cleanup() {
        let parent = tempfile::tempdir().unwrap();
        let cache = parent.path().join("target");
        let first = writer_lease(&cache).unwrap();
        let second = writer_lease(&cache).unwrap();
        assert!(try_exclusive_lease(&cache).unwrap().is_none());
        drop(first);
        assert!(try_exclusive_lease(&cache).unwrap().is_none());
        drop(second);
        let cleanup = try_exclusive_lease(&cache).unwrap().unwrap();
        assert_eq!(
            writer_lease(&cache).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        drop(cleanup);
        assert!(writer_lease(&cache).is_ok());
    }
    #[test]
    #[cfg(unix)]
    fn reclaim_releases_lease_even_with_an_inherited_descriptor() {
        let parent = tempfile::tempdir().unwrap();
        let cache = parent.path().join("target");
        let lease = try_exclusive_lease(&cache).unwrap().unwrap();
        // dup and fork share the same open file description. Model a concurrent
        // spawn retaining it before exec closes its CLOEXEC descriptors.
        let inherited = lease.0.try_clone().unwrap();
        assert!(try_exclusive_lease(&cache).unwrap().is_none());
        drop(lease);
        assert!(try_exclusive_lease(&cache).unwrap().is_some());
        drop(inherited);
    }
    #[test]
    fn roots_match_host_ready_defaults_overrides_and_expanduser() {
        let home = Path::new("/srv/fixture-home");
        let cwd = Path::new("/work/tree");
        for (value, expected) in [
            (None, "/srv/fixture-home/.cache/plangraph/cargo-target"),
            (Some("~/shared"), "/srv/fixture-home/shared"),
            (Some("/mnt/cache"), "/mnt/cache"),
            (Some("relative/cache"), "/work/tree/relative/cache"),
            (Some(""), "/work/tree/"),
        ] {
            let roots = cache_roots(value.map(OsStr::new), home, cwd).unwrap();
            assert_eq!(
                roots,
                vec![PathBuf::from(expected), home.join(".cache/pg-target-po")]
            );
        }
        assert_eq!(
            cache_roots(Some(OsStr::new("~/.cache/pg-target-po")), home, cwd)
                .unwrap()
                .len(),
            1
        );
        #[cfg(unix)]
        assert_eq!(
            cache_roots(Some(OsStr::new("~root/cache")), home, cwd).unwrap()[0],
            user_home("root").unwrap().join("cache")
        );
    }
}
