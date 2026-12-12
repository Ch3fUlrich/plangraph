//! A broken lab section must not stop a spawn that does not use the lab.
use pg_worker_core::lab_profile::Lab;

#[test]
fn a_broken_lab_section_reads_as_the_normal_profile_with_a_warning() {
    let dir = tempfile::tempdir().unwrap();
    let site = dir.path().join("site.toml");
    std::fs::write(&site, "[lab]\nenabled = true\nwriter_home = \"relative\"\n").unwrap();
    std::env::set_var("PLANGRAPH_SITE_CONFIG", &site);
    assert!(
        Lab::load().is_err(),
        "the strict loader still refuses the section"
    );
    let lab = Lab::load_or_warn();
    assert!(!lab.enabled);
}
