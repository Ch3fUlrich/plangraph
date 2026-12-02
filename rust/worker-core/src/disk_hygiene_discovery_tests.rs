use super::*;

#[test]
fn round2_nested_cap_profile_keeps_the_shared_mount_boundary_and_nested_lease() {
    let tmp = tempfile::tempdir().unwrap();
    let primary = tmp.path().canonicalize().unwrap();
    let nested = primary.join("nested");
    let profile = nested.join("debug");
    let now = SystemTime::now();
    crate::private_targets::seed_cargo_fixture(
        &nested,
        now - Duration::from_secs(7 * 86_400),
        true,
    )
    .unwrap();
    let shared = [primary.clone()];
    let layout = Layout {
        repo: &primary,
        roots: &[],
        scratch: &[],
        shared: &shared,
        home: &primary,
        cache: None,
        shm: None,
        cap: 1,
    };
    let mut found = vec![];
    let mut sweep = vec![];
    layout
        .nested_targets(std::iter::empty(), &mut found, &mut sweep, now, &mut || {
            true
        })
        .unwrap();
    let whole = found.iter().find(|item| item.path == nested).unwrap();
    let debug = found.iter().find(|item| item.path == profile).unwrap();
    assert_eq!(debug.lease_root, nested);
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    crate::reap_journal::with_inventory(Some(vec![primary]), || {
        assert_eq!(whole.safe(uid), Ok(()));
        assert_eq!(debug.safe(uid), Ok(()));
    });
    crate::reap_journal::with_inventory(Some(vec![nested]), || {
        assert_eq!(whole.safe(uid), Err("unsafe"));
        assert_eq!(debug.safe(uid), Err("unsafe"));
    });
}
