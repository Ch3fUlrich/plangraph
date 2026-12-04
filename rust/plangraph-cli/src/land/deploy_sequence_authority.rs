//! Replay admission from an explicitly supplied, protected authorization record.
use super::Fault;
use std::path::Path;

pub(super) struct Authority<'a> {
    root: &'a Path,
    fixture: bool,
}

impl Authority<'_> {
    pub(super) fn production() -> Self {
        Self {
            root: Path::new("/etc/plangraph/rollout-tokens"),
            fixture: false,
        }
    }
}

#[cfg(all(test, unix))]
impl<'a> Authority<'a> {
    pub(super) fn fixture(root: &'a Path) -> Self {
        Self {
            root,
            fixture: true,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Scope<'a> {
    pub worktree: &'a Path,
    pub hosts: [&'a str; 3],
}

impl Scope<'_> {
    pub(super) fn validate(&self) -> Result<(), Fault> {
        let unique = self.hosts.iter().collect::<std::collections::BTreeSet<_>>();
        if unique.len() != self.hosts.len() || !self.hosts.iter().all(|name| hostname(name)) {
            return Err(refuse(
                "rollout requires three explicit, distinct hostnames",
            ));
        }
        Ok(())
    }
}

fn hostname(name: &str) -> bool {
    name.len() <= 253
        && name.split('.').all(|label| {
            let alnum = |byte: &u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
            let label = label.as_bytes();
            label.len() <= 63
                && label.first().is_some_and(alnum)
                && label.last().is_some_and(alnum)
                && label.iter().all(|byte| alnum(byte) || *byte == b'-')
        })
}

fn refuse(reason: &str) -> Fault {
    Fault::Refused(reason.to_owned())
}

#[cfg(unix)]
mod unix {
    use super::{refuse, Authority, Fault, Path, Scope};
    use serde::Deserialize;
    use std::fs::{self, OpenOptions};
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    const MAX_TOKEN: u64 = 4096;

    #[derive(Deserialize, PartialEq, Eq)]
    #[serde(rename_all = "snake_case")]
    enum Purpose {
        Live,
        Fixture,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Token {
        version: u32,
        purpose: Purpose,
        revision: String,
        hosts: [String; 3],
        expires_at_micros: i64,
    }

    impl Authority<'_> {
        pub(in super::super) fn require(
            &self,
            token: Option<&Path>,
            scope: Scope<'_>,
            revision: &str,
            fixture_now: i64,
        ) -> Result<(), Fault> {
            let token =
                token.ok_or_else(|| refuse("APPLY requires an explicit trusted run token"))?;
            if token.parent() != Some(self.root) || !token.is_absolute() {
                return Err(refuse(
                    "rollout token must be in the trusted token directory",
                ));
            }
            let root = self
                .root
                .canonicalize()
                .map_err(|_| refuse("trusted rollout token directory is unavailable"))?;
            let worktree = scope
                .worktree
                .canonicalize()
                .map_err(|_| refuse("rollout worktree cannot be verified"))?;
            if root != self.root || root.starts_with(worktree) {
                return Err(refuse(
                    "trusted token directory must be canonical and outside the worktree",
                ));
            }

            let fixture = self.fixture && cfg!(test);
            let now = if fixture {
                fixture_now
            } else {
                chrono::Utc::now().timestamp_micros()
            };
            let root_meta = fs::metadata(&root)
                .map_err(|_| refuse("trusted rollout token directory is unavailable"))?;
            let owner = if fixture { root_meta.uid() } else { 0 };
            let trusted_directory = |path: &Path| {
                fs::symlink_metadata(path).is_ok_and(|meta| {
                    meta.is_dir() && meta.uid() == owner && meta.mode() & 0o022 == 0
                })
            };
            if !trusted_directory(&root) || (!fixture && !root.ancestors().all(trusted_directory)) {
                return Err(refuse(
                    "rollout token directory is not controlled by the trusted owner",
                ));
            }
            let file = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
                .open(token)
                .map_err(|_| refuse("trusted rollout token is unavailable"))?;
            let meta = file
                .metadata()
                .map_err(|_| refuse("trusted rollout token is unreadable"))?;
            if !meta.is_file()
                || meta.nlink() != 1
                || meta.uid() != owner
                || meta.mode() & 0o022 != 0
            {
                return Err(refuse("rollout token is not a protected regular file"));
            }
            let mut bytes = Vec::new();
            file.take(MAX_TOKEN + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| refuse("trusted rollout token is unreadable"))?;
            if bytes.len() as u64 > MAX_TOKEN {
                return Err(refuse("trusted rollout token exceeds its size limit"));
            }
            let permit: Token = serde_json::from_slice(&bytes)
                .map_err(|_| refuse("trusted rollout token has an invalid schema"))?;
            let purpose = if fixture {
                Purpose::Fixture
            } else {
                Purpose::Live
            };
            if permit.version != 1
                || permit.purpose != purpose
                || permit.revision != revision
                || permit.hosts.each_ref().map(String::as_str) != scope.hosts
                || permit.expires_at_micros <= now
                || (fixture && !scope.hosts.iter().all(|name| name.ends_with(".invalid")))
            {
                return Err(refuse(
                    "trusted rollout token does not authorize this revision, host roster, or time",
                ));
            }
            Ok(())
        }
    }
}

#[cfg(not(unix))]
impl Authority<'_> {
    pub(super) fn require(
        &self,
        _: Option<&Path>,
        scope: Scope<'_>,
        _: &str,
        _: i64,
    ) -> Result<(), Fault> {
        let _ = (self.root, self.fixture, scope.worktree);
        Err(refuse(
            "trusted rollout tokens require Unix file ownership checks",
        ))
    }
}
