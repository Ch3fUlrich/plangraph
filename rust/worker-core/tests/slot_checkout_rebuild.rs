//! A slot's persistent checkout moved to a head that changes one crate rebuilds only that crate
//! and its dependents; a fresh checkout of the same head would rebuild all of them.
use pg_worker_core::worktree::refresh_persistent;
use std::path::Path;
use std::process::Command;

fn run(dir: &Path, program: &str, args: &[&str]) -> String {
    let out = Command::new(program)
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env_remove("CARGO_BUILD_BUILD_DIR")
        // The test reads cargo's plain status lines; CI may ask for coloured or quiet output.
        .env("CARGO_TERM_COLOR", "never")
        .env("CARGO_TERM_QUIET", "false")
        .output()
        .unwrap();
    assert!(out.status.success(), "{program} {args:?}: {out:?}");
    String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned()
}

fn crate_files(root: &Path, name: &str, dep: Option<&str>, body: &str) {
    let dir = root.join(name);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    let dep = dep.map_or(String::new(), |d| {
        format!("{d} = {{ path = \"../{d}\" }}\n")
    });
    std::fs::write(
        dir.join("Cargo.toml"),
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n{dep}"),
    )
    .unwrap();
    std::fs::write(dir.join("src/lib.rs"), body).unwrap();
}

/// The crates cargo compiled in one build, from its `Compiling <name> v0.1.0` lines.
fn compiled(output: &str) -> Vec<String> {
    let mut names: Vec<String> = output
        .lines()
        .filter_map(|line| line.trim().strip_prefix("Compiling "))
        .filter_map(|rest| rest.split_whitespace().next().map(String::from))
        .collect();
    names.sort();
    names
}

#[test]
fn a_one_crate_change_in_the_slot_checkout_rebuilds_that_crate_and_its_dependents() {
    let repo = tempfile::tempdir().unwrap();
    let r = repo.path();
    run(r, "git", &["init", "-q", "-b", "main"]);
    run(r, "git", &["config", "user.email", "t@example.com"]);
    run(r, "git", &["config", "user.name", "tester"]);
    run(r, "git", &["config", "commit.gpgsign", "false"]);
    std::fs::write(
        r.join("Cargo.toml"),
        "[workspace]\nmembers = [\"base\", \"top\", \"other\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    std::fs::write(r.join(".gitignore"), "target\n").unwrap();
    crate_files(r, "base", None, "pub fn one() -> u32 { 1 }\n");
    crate_files(
        r,
        "top",
        Some("base"),
        "pub fn two() -> u32 { base::one() + 1 }\n",
    );
    crate_files(r, "other", None, "pub fn three() -> u32 { 3 }\n");
    run(r, "git", &["add", "-A"]);
    run(r, "git", &["commit", "-qm", "first"]);
    let first = run(r, "git", &["rev-parse", "HEAD"]).trim().to_owned();
    std::fs::write(r.join("base/src/lib.rs"), "pub fn one() -> u32 { 10 }\n").unwrap();
    run(r, "git", &["commit", "-qam", "base changes"]);
    let second = run(r, "git", &["rev-parse", "HEAD"]).trim().to_owned();

    let slot = tempfile::tempdir().unwrap();
    let src = slot.path().join("slot-1.src");
    let target = slot.path().join("slot-1");
    let build = |dir: &Path| {
        let target = target.to_string_lossy().into_owned();
        run(
            dir,
            "cargo",
            &["build", "--workspace", "--target-dir", &target],
        )
    };
    refresh_persistent(r, &src, &first).unwrap();
    assert_eq!(
        compiled(&build(&src)),
        ["base", "other", "top"],
        "a cold slot builds all"
    );
    // Let a changed file get a later mtime than the build's fingerprints.
    std::thread::sleep(std::time::Duration::from_millis(1100));
    refresh_persistent(r, &src, &second).unwrap();
    assert_eq!(
        compiled(&build(&src)),
        ["base", "top"],
        "the independent crate is reused"
    );
    assert_eq!(
        compiled(&build(&src)),
        Vec::<String>::new(),
        "nothing changed, nothing rebuilt"
    );
}
