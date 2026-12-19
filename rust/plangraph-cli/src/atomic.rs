//! Same-directory atomic replacement. The caller holds a per-target lock.
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub fn private_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

pub fn regular(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(m) if !m.is_file() || m.file_type().is_symlink() => {
            Err(io::Error::other("target must be a regular file"))
        }
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

pub fn lock(path: &Path) -> io::Result<File> {
    lock_with(path, |_| {})
}

pub(crate) fn try_lock(path: &Path) -> io::Result<File> {
    lock_within(path, |_| {}, LOCK_WAIT)
}

/// Observe an existing atomic lock without creating or modifying its file.
pub(crate) fn lock_available(path: &Path) -> io::Result<bool> {
    let path = lock_path(path)?;
    regular(&path)?;
    match File::open(path) {
        Ok(file) => match file.try_lock_shared() {
            Ok(()) => Ok(true),
            Err(fs::TryLockError::WouldBlock) => Ok(false),
            Err(fs::TryLockError::Error(error)) => Err(error),
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error),
    }
}

/// Derive the lock filename from the protected path.
fn lock_path(path: &Path) -> io::Result<PathBuf> {
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing target name"))?;
    Ok(path.with_file_name(format!("{}.plangraph-lock", name.to_string_lossy())))
}

/// Lock a target whose bounded critical section can take longer than a file replacement.
pub(crate) fn lock_for(path: &Path, wait: std::time::Duration) -> io::Result<File> {
    lock_within(path, |_| {}, wait)
}

/// How long a lock attempt retries a `WouldBlock`, in `LOCK_STEP` steps. A flock belongs to the
/// open file description, so a thread that forks while the lock fd is open (before the child's
/// exec closes it) keeps the lock alive briefly after the owner dropped its `File`.
const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(2);
const LOCK_STEP: std::time::Duration = std::time::Duration::from_millis(50);

fn lock_with(path: &Path, after_check: impl FnOnce(&Path)) -> io::Result<File> {
    lock_within(path, after_check, LOCK_WAIT)
}

fn lock_within(
    path: &Path,
    after_check: impl FnOnce(&Path),
    wait: std::time::Duration,
) -> io::Result<File> {
    let lock_path = lock_path(path)?;
    regular(&lock_path)?;
    after_check(&lock_path);
    let mut options = private_options();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        options
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
    }
    let file = match options.open(&lock_path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            options.create_new(false).open(&lock_path)?
        }
        Err(e) => return Err(e),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(io::Error::other("invalid lock file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid is a read-only identity query.
        if metadata.nlink() != 1 || metadata.uid() != unsafe { libc::geteuid() } {
            return Err(io::Error::other("invalid lock ownership or links"));
        }
    }
    let deadline = std::time::Instant::now() + wait;
    loop {
        match file.try_lock() {
            Ok(()) => break,
            Err(std::fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                std::thread::sleep(LOCK_STEP);
            }
            Err(std::fs::TryLockError::WouldBlock) => return Err(io::ErrorKind::WouldBlock.into()),
            Err(std::fs::TryLockError::Error(error)) => return Err(error),
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let current = fs::symlink_metadata(&lock_path)?;
        if current.file_type().is_symlink()
            || current.dev() != metadata.dev()
            || current.ino() != metadata.ino()
            || current.nlink() != 1
        {
            return Err(io::Error::other("lock path changed"));
        }
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    Ok(file)
}

pub fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_with(path, bytes, |_| Ok(()))
}

/// Replace a file that other readers share (a tracked file): the replacement keeps the
/// existing file's permissions instead of the private temp file's 0600.
pub fn write_keeping_permissions(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let permissions = match fs::metadata(path) {
        Ok(metadata) => Some(metadata.permissions()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    write_with(path, bytes, |file| match permissions {
        Some(permissions) => file.set_permissions(permissions),
        None => Ok(()),
    })
}

#[cfg(unix)]
/// Replace a regular file with executable bytes.
pub fn write_executable(path: &Path, bytes: &[u8]) -> io::Result<()> {
    publish_executable_with(path, |file| file.write_all(bytes))
}

/// Stream an executable into a staging file, then replace the destination directory entry.
pub(crate) fn publish_executable_with(
    path: &Path,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    replace_with(path, |file| {
        write(file)?;
        #[cfg(unix)]
        {
            set_executable(file)
        }
        #[cfg(not(unix))]
        {
            Ok(())
        }
    })
}

/// Set the executable mode on a staged file before publication.
#[cfg(unix)]
fn set_executable(file: &File) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(fs::Permissions::from_mode(0o755))
}

fn write_with(
    path: &Path,
    bytes: &[u8],
    prepare: impl FnOnce(&File) -> io::Result<()>,
) -> io::Result<()> {
    replace_with(path, |file| {
        file.write_all(bytes)?;
        prepare(file)
    })
}

/// Atomically copy a regular file, retaining its permissions and streaming its contents.
pub(crate) fn copy(from: &Path, to: &Path) -> io::Result<()> {
    regular(from)?;
    let mut source = File::open(from)?;
    let permissions = source.metadata()?.permissions();
    replace_with(to, |file| {
        io::copy(&mut source, file)?;
        file.set_permissions(permissions)
    })
}

/// Stage file contents next to their destination before replacing the name.
fn replace_with(path: &Path, prepare: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
    regular(path)?;
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("missing parent"))?;
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    prepare(file.as_file_mut())?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|e| e.error)?;
    #[cfg(unix)]
    File::open(parent)?.sync_all()?;
    Ok(())
}

pub fn backup(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let prefix = format!(
        "{}.plangraph-backup-",
        path.file_name().unwrap().to_string_lossy()
    );
    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%S%.9fZ");
    let target = path.with_file_name(format!("{prefix}{stamp}"));
    let mut file = private_options().open(target)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    let mut backups = fs::read_dir(path.parent().unwrap())?
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|s| s.starts_with(&prefix))
                && entry.file_type().is_ok_and(|t| t.is_file())
        })
        .map(|entry| entry.path())
        .collect::<Vec<_>>();
    backups.sort();
    let excess = backups.len().saturating_sub(3);
    for old in backups.into_iter().take(excess) {
        fs::remove_file(old)?;
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    #[test]
    fn lock_swap_to_symlink_cannot_open_or_modify_victim() {
        let root = tempfile::tempdir().unwrap();
        let victim = root.path().join("victim");
        fs::write(&victim, b"unchanged").unwrap();
        assert!(lock_with(&root.path().join("target"), |path| {
            std::os::unix::fs::symlink(&victim, path).unwrap();
        })
        .is_err());
        assert_eq!(fs::read(victim).unwrap(), b"unchanged");
    }

    #[cfg(unix)]
    #[test]
    fn lock_outlives_drop_while_a_forked_child_holds_the_fd_and_is_then_acquired() {
        use std::os::unix::process::CommandExt;
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("target");
        let first = lock(&target).unwrap();
        let mut fds = [0 as libc::c_int; 2];
        // SAFETY: fds is a two-element array, as pipe(2) requires.
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let (read_fd, write_fd) = (fds[0], fds[1]);
        let mut command = std::process::Command::new("true");
        // SAFETY: the hook only calls write(2) and usleep(3) between fork and exec.
        unsafe {
            command.pre_exec(move || {
                libc::write(write_fd, b"f".as_ptr().cast(), 1);
                libc::usleep(200_000);
                Ok(())
            });
        }
        let child = std::thread::spawn(move || command.status().unwrap());
        let mut byte = [0u8; 1];
        // SAFETY: byte is one writable byte; the child writes one once it has forked.
        assert_eq!(
            unsafe { libc::read(read_fd, byte.as_mut_ptr().cast(), 1) },
            1
        );
        drop(first); // the child still holds a copy of the open file description for ~200 ms
        let started = std::time::Instant::now();
        assert!(lock(&target).is_ok());
        assert!(started.elapsed() >= std::time::Duration::from_millis(50));
        assert!(child.join().unwrap().success());
        // SAFETY: both ends were opened above and are closed once.
        unsafe {
            libc::close(read_fd);
            libc::close(write_fd);
        }
    }

    #[test]
    fn try_lock_acquires_a_lock_released_within_the_wait() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("target");
        let first = lock(&target).unwrap();
        let holder = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(150));
            drop(first);
        });
        let started = std::time::Instant::now();
        let guard = try_lock(&target).unwrap();
        assert!(started.elapsed() >= std::time::Duration::from_millis(100));
        holder.join().unwrap();
        drop(guard);
    }

    #[test]
    fn lock_held_beyond_the_wait_still_refuses_with_would_block() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("target");
        let _held = lock(&target).unwrap();
        let started = std::time::Instant::now();
        let error =
            lock_within(&target, |_| {}, std::time::Duration::from_millis(150)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert!(started.elapsed() >= std::time::Duration::from_millis(150));
    }
}

#[cfg(all(test, unix))]
#[test]
fn round_two_executable_publication_refuses_a_link() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("original");
    let dest = dir.path().join("link");
    fs::write(&source, "original").unwrap();
    std::os::unix::fs::symlink(&source, &dest).unwrap();
    assert!(publish_executable_with(&dest, |file| file.write_all(b"replacement")).is_err());
    assert!(fs::symlink_metadata(&dest).unwrap().is_symlink());
    assert_eq!(fs::read(source).unwrap(), b"original");
}
