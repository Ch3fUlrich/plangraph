//! Scope cleanup fixtures to the real process that owns their files.

/// Run a cleanup fixture with a private view of its current process's kernel data.
pub fn with_current_process<T>(test: impl FnOnce() -> T) -> T {
    #[cfg(target_os = "linux")]
    {
        let proc = linux::current_process();
        let previous = linux::PROC_ROOT.replace(Some(proc.path().to_path_buf()));
        let _reset = linux::Reset(previous);
        test()
    }
    #[cfg(not(target_os = "linux"))]
    test()
}

#[cfg(target_os = "linux")]
pub(crate) use linux::references;

/// Configure a subprocess to receive the fixture's observed kernel evidence through the reader API.
#[cfg(target_os = "linux")]
pub fn set_command_reader(command: &mut std::process::Command, directory: &std::path::Path) {
    let proc = linux::current_process();
    let rows = super::hygiene::scan_hygiene_processes(
        proc.path(),
        std::time::Instant::now() + std::time::Duration::from_secs(5),
    )
    .unwrap();
    std::fs::write(
        directory.join("inventory-reader.json"),
        serde_json::to_vec(&rows).unwrap(),
    )
    .unwrap();
    let reader = crate::executable_test_support::write_ready_script(
        directory,
        "inventory-reader",
        "#!/bin/sh\n[ \"$#\" -eq 1 ] && [ \"$1\" = --hygiene-references ] || exit 2\nexec cat \"$0.json\"\n",
    );
    command
        .env("PG_PROCESS_INVENTORY", "reader")
        .env("PG_PROCESS_CWD_READER", reader);
}

#[cfg(target_os = "linux")]
mod linux {
    use super::super::hygiene::scan_hygiene_processes;
    use crate::disk_hygiene::HygieneInventory;
    use std::{cell::RefCell, io, os::unix::fs::symlink, path::PathBuf, time::Instant};

    thread_local! {
        pub(super) static PROC_ROOT: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    }

    pub(super) struct Reset(pub(super) Option<PathBuf>);

    impl Drop for Reset {
        /// Restore the calling thread's previous fixture when it exits.
        fn drop(&mut self) {
            PROC_ROOT.replace(self.0.take());
        }
    }

    /// Link the fixture's PID to the live kernel record without enumerating unrelated tasks.
    pub(super) fn current_process() -> tempfile::TempDir {
        let proc = tempfile::tempdir().unwrap();
        symlink(
            "/proc/self",
            proc.path().join(std::process::id().to_string()),
        )
        .unwrap();
        proc
    }

    /// Use the production scanner on the scoped kernel record, if a test supplied one.
    pub(crate) fn references(deadline: Instant) -> Option<io::Result<HygieneInventory>> {
        PROC_ROOT.with_borrow(|root| {
            root.as_deref()
                .map(|root| scan_hygiene_processes(root, deadline))
        })
    }
}
