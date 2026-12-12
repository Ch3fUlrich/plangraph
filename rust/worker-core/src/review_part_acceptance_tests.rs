use super::*;
use crate::review_split::ReviewPart;

#[test]
fn joined_requires_both_families_on_every_exact_part() {
    let manifest = ReviewManifest {
        criteria_digest: String::new(),
        base: "base".into(),
        head: "head".into(),
        parts: (0..2)
            .map(|n| ReviewPart {
                name: Some(format!("integration-{n}")),
                dependency_digest: String::new(),
                paths: vec![format!("src/{n}.rs")],
                hunks: vec![],
                changed_lines: 1,
                file_count: 1,
                digest: format!("patch-{n}"),
            })
            .collect(),
    };
    let digest = manifest.digest();
    let runs: Vec<_> = (0..4).map(|n| format!("run-{n:032x}")).collect();
    let mut votes: Vec<_> = runs
        .iter()
        .enumerate()
        .map(|(i, run)| PartVote {
            run,
            head: "head",
            family: REQUIRED_PART_FAMILIES[i / 2],
            manifest_digest: &digest,
            patch_digest: &manifest.parts[i % 2].digest,
            index: i % 2,
            verdict: SeatVerdict::Pass,
        })
        .collect();
    let validate = |votes: &[PartVote<'_>]| {
        joined_part_verdict(
            &manifest,
            "head",
            &REQUIRED_PART_FAMILIES,
            votes.iter().cloned(),
        )
    };
    assert_eq!(validate(&votes[..1]).unwrap(), SeatVerdict::Pending);
    assert_eq!(validate(&votes[..3]).unwrap(), SeatVerdict::Pending);
    assert_eq!(validate(&votes).unwrap(), SeatVerdict::Pass);
    votes[0].verdict = SeatVerdict::RequestChanges;
    assert_eq!(validate(&votes).unwrap(), SeatVerdict::RequestChanges);
    votes[0].manifest_digest = "different";
    assert!(validate(&votes).is_err());
}

fn witness(manifest: &ReviewManifest, index: usize, family: &str, id: usize) -> Value {
    let path = &manifest.parts[index].paths[0];
    serde_json::json!({
        "run_id":format!("run-{id:032x}"), "status":"completed", "role":"review", "exit_code":0,
        "head_sha":manifest.head, "served_model":format!("{family}-reviewer"), "served_family":family,
        "chosen_leg":{"family":family}, "witness_kind":"response-side-gateway-call-log",
        "review_group":{"head":manifest.head,"manifest_digest":manifest.digest(),
            "patch_digest":manifest.parts[index].digest,"index":index+1},
        "stdout_tail":format!("HEAD: {}\nFILES READ: {path}\nTEST-GAMING: no\nVERDICT: ACCEPT\n", manifest.head),
    })
}

#[test]
fn split_join_accepts_the_routed_subq_substitute_only_in_its_slot() {
    let manifest = ReviewManifest {
        criteria_digest: String::new(),
        base: "base".into(),
        head: "a".repeat(40),
        parts: [None, Some("integration".into())]
            .into_iter()
            .map(|name| ReviewPart {
                name,
                dependency_digest: String::new(),
                paths: vec!["src/lib.rs".into()],
                hunks: vec![],
                changed_lines: 1,
                file_count: 1,
                digest: "patch".into(),
            })
            .collect(),
    };
    let mut seats = Vec::new();
    for index in 0..manifest.parts.len() {
        seats.push(witness(&manifest, index, "muse", 2 * index + 1));
        let mut alternate = witness(&manifest, index, "deepseek", 2 * index + 2);
        alternate["chosen_leg"]["id"] = serde_json::json!("opencode-go-deepseek-v4-flash");
        seats.push(alternate);
    }
    let mut group = serde_json::json!({
        "manifest": manifest,
        "manifest_digest": manifest.digest(),
        "seats": seats,
    });
    assert_eq!(
        validate_review_join(&group, &manifest.head, &[]).unwrap(),
        SeatVerdict::Pass
    );
    assert!(validate_review_join(&group, &manifest.head, &["deepseek".into()]).is_err());
    group["seats"][1]["chosen_leg"]["id"] = serde_json::json!("other-deepseek");
    assert!(validate_review_join(&group, &manifest.head, &[]).is_err());
}

#[test]
fn fix_round_reuses_only_unchanged_scopes_and_preserves_original_runs() {
    use crate::review_split::ReviewHunk;
    let parts = (0..3)
        .map(|index| {
            let path = format!("src/{index}.rs");
            ReviewPart {
                name: (index == 2).then(|| "integration".into()),
                dependency_digest: format!("dependency-{index}"),
                paths: vec![path.clone()],
                hunks: (index != 2)
                    .then_some(ReviewHunk {
                        paths: vec![path],
                        patch_start: 0,
                        patch_end: 10,
                        changed_lines: 1,
                    })
                    .into_iter()
                    .collect(),
                changed_lines: 1,
                file_count: 1,
                digest: format!("patch-{index}"),
            }
        })
        .collect();
    let old = ReviewManifest {
        criteria_digest: "criteria".into(),
        base: "base".into(),
        head: "a".repeat(40),
        parts,
    };
    let mut new = old.clone();
    new.head = "b".repeat(40);
    new.parts[1].dependency_digest = "changed-caller".into();
    let prior_seats: Vec<_> = REQUIRED_PART_FAMILIES
        .iter()
        .enumerate()
        .flat_map(|(family_index, family)| {
            let old = &old;
            (0..3).map(move |part| witness(old, part, family, family_index * 3 + part + 1))
        })
        .collect();
    let prior = serde_json::json!({"manifest":old, "seats":prior_seats});
    let reused = reusable_part_receipts(&new, &prior);
    assert_eq!(reused.len(), 2);
    assert!(reused
        .iter()
        .all(|proof| proof["index"] == 1 && proof["record"]["head_sha"] == old.head));
    let mut seats: Vec<_> = reused.iter().map(|proof| proof["record"].clone()).collect();
    for (family_index, family) in REQUIRED_PART_FAMILIES.iter().enumerate() {
        seats.push(witness(&new, 1, family, 8 + family_index));
        seats.push(witness(&new, 2, family, 10 + family_index));
    }
    let group = serde_json::json!({"manifest":new,"manifest_digest":new.digest(),"reused":reused,"seats":seats});
    assert_eq!(
        validate_review_join(&group, &new.head, &[]).unwrap(),
        SeatVerdict::Pass
    );
    new.criteria_digest = "new criteria".into();
    assert!(reusable_part_receipts(&new, &prior).is_empty());
}
