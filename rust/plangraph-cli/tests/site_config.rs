//! The site config file: defaults, the documented example, refusals and path expansion.
use plangraph_cli::site::config::{expand, SiteConfig};
use std::path::Path;

#[test]
fn a_missing_file_gives_the_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = SiteConfig::load_from(&dir.path().join("absent.toml")).unwrap();
    assert_eq!(cfg.paths.checkout, "~/code/plangraph");
    assert_eq!(cfg.host_run.base, "origin/main");
    assert_eq!(cfg.host_run.jobs, 16);
    assert_eq!(cfg.keeper.timeout_s, 60);
    assert!(cfg.keeper.url.is_none() && cfg.keeper.profiles.is_empty());
    assert_eq!(cfg.resume.stale_minutes, 30);
    let dirs: Vec<(&str, usize)> = cfg
        .site_check
        .dirs
        .iter()
        .map(|d| (d.path.as_str(), d.depth))
        .collect();
    assert_eq!(
        dirs,
        [
            ("~/.local/bin", 1),
            ("~/.local/libexec", 1),
            ("~/.local/share/plangraph/handoffs", 3)
        ]
    );
}

#[test]
fn the_documented_example_parses() {
    let doc = include_str!("../../../docs/site-config.md");
    let start = doc
        .find("```toml\n")
        .expect("docs/site-config.md has a toml example")
        + 8;
    let end = start + doc[start..].find("```").unwrap();
    let cfg = SiteConfig::parse(&doc[start..end]).unwrap();
    assert_eq!(cfg.host_run.host.as_deref(), Some("build-host"));
    assert!(cfg.keeper.profiles.contains_key("plan-order"));
    assert_eq!(
        cfg.resume.projects.get("plan-order").map(String::as_str),
        Some("plangraph")
    );
    assert!(!cfg.site_check.allow.is_empty());
}

#[test]
fn unknown_keys_are_refused_with_the_key_only() {
    let err = SiteConfig::parse("[paths]\nchekout = \"/secret/path\"\n").unwrap_err();
    assert!(err.contains("unknown field `chekout`"), "{err}");
    assert!(!err.contains("/secret/path"), "{err}");
}

#[test]
fn tilde_paths_expand_from_home() {
    let home = Path::new("/h");
    assert_eq!(expand(home, "~"), Path::new("/h"));
    assert_eq!(expand(home, "~/a/b"), Path::new("/h/a/b"));
    assert_eq!(expand(home, "/abs"), Path::new("/abs"));
    assert_eq!(expand(home, "~other/x"), Path::new("~other/x"));
}
