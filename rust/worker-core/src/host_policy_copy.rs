//! Where every host keeps its copy of the fleet launch policy.
use std::path::{Path, PathBuf};

/// File name of the fleet launch policy, in `router/ops/` and in the per-host copy.
pub const FILENAME: &str = "fleet-launch-policy.json";

/// The copy `host-sync` installs and `pg-spawnd` reads: `<config root>/plangraph/fleet-launch-policy.json`.
pub fn under(config_root: &Path) -> PathBuf {
    config_root.join("plangraph").join(FILENAME)
}
