use super::*;
use crate::land::build_tests::{part, Fx};

#[test]
fn admission_uses_available_runner_and_host_slots_for_disjoint_stacks() {
    let fx = Fx::new();
    let base = fx.base();
    let a = fx.commit(&base, "first.txt", "first\n");
    let child = fx.commit(&a, "above.txt", "above\n");
    let overlap = fx.commit(&base, "above.txt", "rival\n");
    let b = fx.commit(&base, "second.txt", "second\n");
    let ready = vec![
        part(1, &a, None),
        part(2, &child, Some((1, &a))),
        part(3, &overlap, None),
        part(4, &b, None),
    ];
    let choose = |hosts, runners| {
        select(
            fx.path(),
            &base,
            &ready,
            &[],
            hosts,
            runners,
            split::START_SIZE,
        )
        .unwrap()
        .into_iter()
        .map(|train| train.into_iter().map(|p| p.pr).collect::<Vec<_>>())
        .collect::<Vec<_>>()
    };
    assert_eq!(choose(3, 2), [vec![1, 2], vec![4]]);
    assert_eq!(choose(1, 3), [vec![1, 2]]);
    assert!(choose(3, 0).is_empty());
    let occupied = select(
        fx.path(),
        &base,
        &ready,
        &ready[2..3],
        3,
        3,
        split::START_SIZE,
    )
    .unwrap();
    assert_eq!(occupied, [vec![ready[3].clone()]]);
}

#[test]
fn an_active_file_blocks_a_candidate_path_under_that_name() {
    assert!(overlaps(b"directory", b"directory/entry"));
    assert!(overlaps(b"directory/entry", b"directory"));
    assert!(!overlaps(b"directory-one", b"directory-two"));
}

/// A dependency chain can fill the current train cap without admitting its unlanded suffix.
#[test]
fn an_oversized_stack_admits_only_a_dependency_closed_prefix() {
    let fx = Fx::new();
    let base = fx.base();
    let mut ready: Vec<PartIn> = Vec::new();
    for pr in 1..=5 {
        let parent = ready.last().map(|part| (part.pr, part.head.as_str()));
        let head = fx.commit(
            parent.map_or(base.as_str(), |(_, head)| head),
            &format!("part-{pr}"),
            "fixture\n",
        );
        ready.push(part(pr, &head, parent));
    }
    let trains = select(fx.path(), &base, &ready, &[], 2, 2, split::START_SIZE).unwrap();
    assert_eq!(trains, [ready[..4].to_vec()]);
    let after_red = split::TrainSize::default().after(false);
    let trains = select(fx.path(), &base, &ready, &[], 2, 2, after_red.0).unwrap();
    assert_eq!(trains, [ready[..2].to_vec()]);
}
