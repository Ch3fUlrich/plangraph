use super::*;

/// An otherwise eligible lane stays in place when site policy protects its repository.
#[test]
fn protected_projects_keep_remote_lanes_in_dry_run_and_apply() {
    let f = Fixture::new();
    let merged = f.lane("lane/finished", "main", "m.txt", "m\n");
    f.main_ff("lane/finished");
    f.hook_on(true);
    let config = f.root.path().join(".config/plangraph");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("protected-projects.json"), r#"["work"]"#).unwrap();
    for args in [&[][..], &["--apply"][..]] {
        let (code, output) = f.cleanup(args);
        assert_eq!(code, 0, "{output}");
        assert!(output.contains("protected project"), "{output}");
        assert_eq!(f.heads(), ["finished"]);
    }
    assert!(!f.restore_text().contains(&merged));
}
