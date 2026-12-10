//! A dev build keeps line tables only, for the workspace and its dependencies alike, so a slot's
//! target stays small and survives between fast checks instead of being trimmed to nothing.
use std::path::Path;

#[test]
fn dev_profile_keeps_line_tables_only_for_workspace_and_dependencies() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../Cargo.toml");
    let text = std::fs::read_to_string(manifest).unwrap();
    let doc: toml::Table = text.parse().unwrap();
    let dev = &doc["profile"]["dev"];
    assert_eq!(dev["debug"].as_str(), Some("line-tables-only"));
    assert_eq!(
        dev["package"]["*"]["debug"].as_str(),
        Some("line-tables-only")
    );
}
