use super::build::{build, verify_manifest, verify_result};
use super::git;
use crate::land::build_tests::{part, Fx};

#[test]
fn replays_only_the_selected_writers_commits() {
    let fixture = Fx::new();
    let main = fixture.base();
    let a = fixture.commit(&main, "shared", "unaccepted change\n");
    let b = fixture.commit(&a, "shared", "dependent change\n");
    let c = fixture.commit(&a, "independent", "independent change\n");
    let d = fixture.commit(&a, "another", "another independent change\n");
    let mut b = part(2, &b, Some((1, &a)));
    let mut c = part(3, &c, Some((1, &a)));
    let mut d = part(4, &d, Some((1, &a)));
    for row in [&mut b, &mut c, &mut d] {
        row.own_base = Some(a.clone());
    }
    let input = fixture.input(vec![b, c, d], "", Some(4));
    let result = build(&input).unwrap();
    let manifest = result.manifest.unwrap();
    verify_result(fixture.path(), &main, &result.result, Some(&manifest)).unwrap();
    verify_manifest(fixture.path(), &manifest, &input.parts).unwrap();
    assert_eq!(result.result.merged, [3, 4]);
    assert_eq!(result.result.left_out[0].pr, 2);
    assert!(!git::is_ancestor(fixture.path(), &a, &manifest.train_sha).unwrap());
    let paths = git::out(
        fixture.path(),
        &["ls-tree", "--name-only", &manifest.train_sha],
    )
    .unwrap();
    assert!(paths.lines().any(|file| file == "independent"));
    assert!(!paths.lines().any(|file| file == "shared"));
}
