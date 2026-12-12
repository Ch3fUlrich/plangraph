use super::*;

fn profile(selection: &str) -> HostProfile {
    HostProfile::parse(&format!(
        r#"
host = "build-1"
python_env = "$HOME/code/plangraph/.venv"
max_writers = 6
pool_slots = 4
[traits]
arch = "x86_64"
cpus = 32
gpu = true
net = "fast"
[selection]
build = "{selection}"
[[drives]]
path = "/mnt/a"
roles = ["build", "worktree"]
order = 1
min_free_gb = 50
[[drives]]
path = "/mnt/b/"
roles = ["build", "tmp"]
order = 2
min_free_gb = 50
[[drives]]
path = "/mnt/c"
roles = ["cache"]
order = 3
"#
    ))
    .unwrap()
}

fn free<'a>(table: &'a [(&'a str, u64)]) -> impl Fn(&Drive) -> Option<u64> + 'a {
    move |d| table.iter().find(|(p, _)| *p == d.path).map(|(_, f)| *f)
}

fn names(picks: &[Option<&Drive>]) -> Vec<String> {
    picks
        .iter()
        .map(|d| d.map_or("none".into(), |d| d.path.clone()))
        .collect()
}

#[test]
fn zero_writer_places_preserves_the_cargo_pool_minimum() {
    let profile =
        HostProfile::parse("host = \"fixture\"\nwriter_places = 0\npool_slots = 1\n").unwrap();
    assert_eq!(profile.writer_limit(), Some(0));
    assert_eq!(profile.pool_slots, Some(1));
    assert!(HostProfile::parse("host = \"fixture\"\nwriter_places = 0\npool_slots = 0\n").is_err());
}

#[test]
fn explicit_writer_places_wins_and_projects_have_separate_limits() {
    let profile = HostProfile::parse(
        "host = \"fixture\"\nmax_writers = 8\nwriter_places = 2\n[project_writer_places]\nstandalone = 10\n",
    )
    .unwrap();
    assert_eq!(profile.writer_limit(), Some(2));
    assert_eq!(profile.project_writer_places["standalone"], 10);
    assert!(
        HostProfile::parse("host = \"fixture\"\n[project_writer_places]\nstandalone = 1025\n")
            .is_err()
    );
}

#[test]
fn round_robin_selects_two_build_drives_alternately() {
    let p = profile("round-robin");
    let table = [("/mnt/a", 500), ("/mnt/b/", 500)];
    let picks: Vec<_> = (0..4)
        .map(|n| p.pick(DriveRole::Build, n, &free(&table)))
        .collect();
    assert_eq!(names(&picks), ["/mnt/a", "/mnt/b/", "/mnt/a", "/mnt/b/"]);
}

#[test]
fn round_robin_skips_a_drive_without_room() {
    let p = profile("round-robin");
    let table = [("/mnt/a", 10), ("/mnt/b/", 500)];
    let picks: Vec<_> = (0..3)
        .map(|n| p.pick(DriveRole::Build, n, &free(&table)))
        .collect();
    assert_eq!(names(&picks), ["/mnt/b/", "/mnt/b/", "/mnt/b/"]);
}

#[test]
fn ordered_selects_the_first_drive_with_room() {
    let p = profile("ordered");
    let roomy = [("/mnt/a", 500), ("/mnt/b/", 900)];
    assert_eq!(
        p.pick(DriveRole::Build, 7, &free(&roomy)).unwrap().path,
        "/mnt/a"
    );
    let full = [("/mnt/a", 49), ("/mnt/b/", 900)];
    assert_eq!(
        p.pick(DriveRole::Build, 7, &free(&full)).unwrap().path,
        "/mnt/b/"
    );
}

#[test]
fn most_free_selects_the_roomiest_and_breaks_ties_by_order() {
    let p = profile("most-free");
    let table = [("/mnt/a", 100), ("/mnt/b/", 300)];
    assert_eq!(
        p.pick(DriveRole::Build, 0, &free(&table)).unwrap().path,
        "/mnt/b/"
    );
    let tie = [("/mnt/a", 300), ("/mnt/b/", 300)];
    assert_eq!(
        p.pick(DriveRole::Build, 0, &free(&tie)).unwrap().path,
        "/mnt/a"
    );
}

#[test]
fn pinned_never_falls_back_to_another_drive() {
    let p = profile("pinned");
    let ok = [("/mnt/a", 500), ("/mnt/b/", 900)];
    assert_eq!(
        p.pick(DriveRole::Build, 3, &free(&ok)).unwrap().path,
        "/mnt/a"
    );
    let full = [("/mnt/a", 1), ("/mnt/b/", 900)];
    assert!(p.pick(DriveRole::Build, 3, &free(&full)).is_none());
}

#[test]
fn a_missing_or_full_drive_is_drift() {
    let p = profile("ordered");
    let table = [("/mnt/a", 20)];
    let found = p.drift(&free(&table));
    assert_eq!(
        found.iter().map(ToString::to_string).collect::<Vec<_>>(),
        [
            "drive below min_free_gb: /mnt/a: free 20 GB, need 50 GB",
            "drive missing: /mnt/b/",
            "drive missing: /mnt/c",
        ]
    );
    let healthy = [("/mnt/a", 60), ("/mnt/b/", 60), ("/mnt/c", 0)];
    assert!(p.drift(&free(&healthy)).is_empty());
}

#[test]
fn the_generated_env_carries_the_profile_paths() {
    let p = profile("ordered");
    let table = [("/mnt/a", 500), ("/mnt/b/", 500), ("/mnt/c", 5)];
    let env = p.env("/srv/h", 0, &free(&table));
    let get = |key: &str| env.get(key).map(String::as_str);
    assert_eq!(get("PLANGRAPH_BUILD_MOUNTS"), Some("/mnt/a:/mnt/b"));
    assert_eq!(get("PLANGRAPH_WORKTREE_MOUNTS"), Some("/mnt/a"));
    assert_eq!(
        get("PLANGRAPH_CARGO_TARGET_DIR"),
        Some("/mnt/a/plangraph/cargo-target")
    );
    assert_eq!(get("TMPDIR"), Some("/mnt/b/plangraph/tmp"));
    assert_eq!(get("XDG_CACHE_HOME"), Some("/mnt/c/plangraph/cache"));
    assert_eq!(get("PLANGRAPH_POOL_SLOTS"), Some("4"));
    assert_eq!(
        get("PREFLIGHT_PYTHON"),
        Some("/srv/h/code/plangraph/.venv/bin/python")
    );
    let file = p.env_file("/srv/h", 0, &free(&table));
    assert!(file.contains("TMPDIR=\"/mnt/b/plangraph/tmp\"\n"), "{file}");
    assert_eq!(
        p.python_bin().as_deref(),
        Some("$HOME/code/plangraph/.venv/bin")
    );
}

#[test]
fn the_schema_refuses_what_placement_cannot_read() {
    let bad = |extra: &str| HostProfile::parse(&format!("host = \"h\"\n{extra}")).unwrap_err();
    assert!(bad("surprise = 1").contains("invalid"));
    assert!(bad("[[drives]]\npath = \"mnt\"\nroles = [\"build\"]\norder = 1").contains("absolute"));
    assert!(bad("[[drives]]\npath = \"/m\"\nroles = []\norder = 1").contains("no role"));
    let two = "[[drives]]\npath = \"/m\"\nroles = [\"build\"]\norder = 1\n[[drives]]\npath = \"/n\"\nroles = [\"tmp\"]\norder = 1";
    assert!(bad(two).contains("order 1 is used twice"));
    assert!(bad("[selection]\nbuild = \"ordered\"").contains("no drive with that role"));
    assert!(bad("[selection]\nbuild = \"fastest\"").contains("invalid"));
    assert!(bad("pool_slots = 0").contains("1 to 1024"));
    assert!(HostProfile::parse("host = \"Bad Host\"")
        .unwrap_err()
        .contains("registry id"));
}

#[test]
fn a_checkout_is_picked_by_the_origin_of_the_local_checkout() {
    let p = HostProfile::parse(
        "host = \"h\"\n[checkouts]\nplangraph = \"$HOME/code/plangraph\"\nsite-data = \"/srv/data\"",
    )
    .unwrap();
    for (origin, want) in [
        ("https://example.invalid/org/site-data.git", "/srv/data"),
        ("git@example.invalid:org/site-data", "/srv/data"),
        (
            "https://example.invalid/org/plangraph/",
            "$HOME/code/plangraph",
        ),
    ] {
        assert_eq!(
            p.checkout_for_origin(origin).map(|(_, path)| path),
            Some(want),
            "{origin}"
        );
    }
    assert!(p
        .checkout_for_origin("https://example.invalid/org/other.git")
        .is_none());
    assert!(HostProfile::parse("host = \"h\"\n[checkouts]\nx = \"rel\"").is_err());
}

#[test]
fn every_checked_in_profile_passes_the_schema() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../configuration/hosts");
    let mut seen = 0;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "toml") {
            let loaded =
                HostProfile::load(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            assert_eq!(
                path.file_stem().unwrap().to_str(),
                Some(loaded.host.as_str())
            );
            seen += 1;
        }
    }
    assert!(
        seen > 0,
        "configuration/hosts holds at least the example profile"
    );
}
