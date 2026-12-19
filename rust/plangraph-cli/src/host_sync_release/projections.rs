//! Refresh both registry projections during release installation.

use pg_worker_core::host_projection;
use std::{io, path::Path};

/// Use the same projection generator and diagnostics as the fleet-sync command.
pub(super) fn refresh(home: &Path) -> io::Result<()> {
    let directory = host_projection::config_dir(home);
    let registry = directory.join("hosts.json");
    if !registry.try_exists()? {
        return Ok(());
    }
    let project = || {
        let data = host_projection::read_file(&registry)?;
        host_projection::sync(&data, &directory, true)
    };
    let changed = project().map_err(|error| {
        io::Error::other(format!(
            "host registry projection generation failed: {error}"
        ))
    })?;
    host_projection::report(&changed, io::stdout().lock())
}
