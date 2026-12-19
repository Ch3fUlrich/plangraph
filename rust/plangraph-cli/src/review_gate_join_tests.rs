use super::*;

/// Publish the same compact receipt and text footer as a passing split review.
fn publish_split(repo: &Path, base: &str, head: &str) -> PathBuf {
    publish_split_parts(repo, base, head, 1)
}

/// Create two independently witnessed votes for every part and publish their exact-head join.
fn publish_split_parts(repo: &Path, base: &str, head: &str, patch_parts: usize) -> PathBuf {
    use crate::{review::parse_args, review_git::ResolvedRange};
    use pg_worker_core::review_split::{ReviewManifest, ReviewPart};

    let git_common_dir = repo.join(".git");
    let manifest = ReviewManifest {
        base: base.into(),
        head: head.into(),
        criteria_digest: String::new(),
        parts: std::iter::repeat_n(None, patch_parts)
            .chain(std::iter::once(Some("integration".into())))
            .enumerate()
            .map(|(index, name)| ReviewPart {
                name,
                paths: vec!["work.txt".into()],
                hunks: vec![],
                changed_lines: 1,
                file_count: 1,
                digest: format!("patch-{index}"),
                dependency_digest: String::new(),
            })
            .collect(),
    };
    let digest = manifest.digest();
    let mut seats = Vec::new();
    for (slot, (family, leg)) in [
        ("muse", "opencode-go-muse-ember"),
        ("deepseek", "opencode-go-deepseek-v4-flash"),
    ]
    .into_iter()
    .enumerate()
    {
        for (index, part) in manifest.parts.iter().enumerate() {
            let run = slot * manifest.parts.len() + index;
            seats.push(serde_json::json!({
                "run_id": format!("run-{run:032x}"),
                "status": "completed", "role": "review", "exit_code": 0,
                "head_sha": head, "served_family": family, "served_model": "fixture",
                "chosen_leg": {"id": leg, "family": family},
                "witness_kind": "response-side-gateway-call-log",
                "review_group": {"head": head, "manifest_digest": digest,
                    "patch_digest": part.digest, "index": index + 1},
                "stdout_tail": format!("HEAD: {head}\nFILES READ: work.txt\nTEST-GAMING: no\nVERDICT: ACCEPT\n"),
            }));
        }
    }
    let group = serde_json::json!({
        "manifest": manifest, "manifest_digest": digest, "seats": seats,
    });
    let path = git_common_dir
        .join("reviews")
        .join(format!("approval-{head}.txt"));
    let range = ResolvedRange {
        repo_root: repo.into(),
        source_root: repo.into(),
        git_common_dir,
        base_sha: base.into(),
        head_sha: head.into(),
        local_seats: false,
    };
    let args = parse_args(&["--head".into(), head.into()])
        .unwrap()
        .unwrap();
    assert_eq!(
        crate::review_join::write_approval(&args, &range, &["openai".into()], &group),
        Ok(0)
    );
    path
}

/// A large manifest uses the same joined approval as a small split.
#[test]
fn gate_accepts_a_large_published_split_join() {
    let (root, base, head) = repo();
    publish_split_parts(root.path(), &base, &head, 1_001);
    assert_eq!(
        crate::review::run(&[
            "--gate".into(),
            "--repo".into(),
            root.path().to_string_lossy().into_owned(),
            "--base".into(),
            base,
            "--head".into(),
            head,
            "--families".into(),
            "2".into(),
        ]),
        0
    );
}

/// Count the actual serving families from the persisted split approval.
#[test]
fn gate_accepts_a_published_split_join() {
    let (root, base, head) = repo();
    publish_split(root.path(), &base, &head);
    let pass = check(root.path(), &head, &base, 2, 300).unwrap();
    assert_eq!(
        pass.families,
        BTreeSet::from(["muse".into(), "deepseek".into()])
    );
}

/// Enforce the approval writer exclusions even when one family would meet the threshold.
#[test]
fn gate_refuses_a_joined_receipt_with_a_writer_family() {
    let (root, base, head) = repo();
    let path = publish_split(root.path(), &base, &head);
    let text = fs::read_to_string(&path).unwrap();
    fs::write(
        &path,
        text.replace("WRITER_FAMILIES: openai", "WRITER_FAMILIES: deepseek"),
    )
    .unwrap();
    let error = check(root.path(), &head, &base, 1, 300)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("split review serving witness is invalid"),
        "{error}"
    );
}

/// Bind the receipt to the text approval even when both bases yield the same fork.
#[test]
fn gate_refuses_a_joined_receipt_with_a_different_base() {
    let (root, base, head) = repo();
    let path = publish_split(root.path(), &base, &head);
    sh(root.path(), &["checkout", "-q", "main"]);
    let main = commit(root.path(), "upstream.txt", 1);
    let text = fs::read_to_string(&path).unwrap();
    fs::write(
        &path,
        text.replace(&format!("BASE: {base}"), &format!("BASE: {main}")),
    )
    .unwrap();
    let error = check(root.path(), &head, &main, 2, 300)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("split review has a different comparison base"),
        "{error}"
    );
}
