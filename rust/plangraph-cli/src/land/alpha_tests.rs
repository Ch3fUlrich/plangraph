use super::build_tests::g;
use super::cli::run_inner;
use std::path::Path;

fn integrate(repo: &Path, head: &str) -> Result<Vec<String>, String> {
    let args = ["alpha", "--repo", repo.to_str().unwrap(), "--head", head].map(str::to_owned);
    run_inner(repo, &args, &|| panic!("fixture needs no Python"))
}

#[test]
fn alpha_keeps_both_writer_heads_and_retains_conflicts_in_the_outbox() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path();
    g(repo, &["init", "-q", "-b", "main"]);
    g(repo, &["commit", "-qm", "base", "--allow-empty"]);
    let base = g(repo, &["rev-parse", "HEAD"]);

    let write = |file: &str, content: &str| {
        g(repo, &["checkout", "-q", "--detach", &base]);
        std::fs::write(repo.join(file), content).unwrap();
        g(repo, &["add", file]);
        g(repo, &["commit", "-qm", "writer change"]);
        g(repo, &["rev-parse", "HEAD"])
    };
    let first = write("first", "one");
    let second = write("second", "two");
    let conflict = write("first", "conflicting");

    std::thread::scope(|scope| {
        let a = scope.spawn(|| integrate(repo, &first));
        let b = scope.spawn(|| integrate(repo, &second));
        a.join().unwrap().unwrap();
        b.join().unwrap().unwrap();
    });
    let alpha = g(repo, &["rev-parse", "alpha"]);
    assert!(super::git::is_ancestor(repo, &first, &alpha).unwrap());
    assert!(super::git::is_ancestor(repo, &second, &alpha).unwrap());
    let finding = integrate(repo, &conflict).unwrap().join("\n");
    assert!(finding.contains("conflict"));
    assert!(finding.contains(&alpha));
    assert!(finding.contains(&conflict));
    assert_eq!(g(repo, &["rev-parse", "alpha"]), alpha);
    assert_eq!(
        g(
            repo,
            &[
                "rev-parse",
                &format!("refs/plangraph/alpha-outbox/{conflict}")
            ]
        ),
        conflict
    );
}
