use super::*;

#[test]
fn the_three_numbers_are_measured_per_window_and_compared_with_the_window_before() {
    let end = 2 * WINDOW_MS;
    let trial = WINDOW_MS;
    let attempt = |run, ended_at| Attempt {
        run: NonZeroU64::new(run).unwrap(),
        number: NonZeroU64::MIN,
        train: Some(NonZeroU64::MIN),
        start: ended_at - 10,
        end: ended_at,
        red: true,
    };
    let part = |batch, item_keys| IncludedPart {
        batch_pr: NonZeroU64::new(batch).unwrap(),
        item_keys,
    };
    let attempts = [
        attempt(1, trial - 1),
        attempt(2, trial),
        attempt(3, trial + 3),
        attempt(4, end),
    ];
    let landings = vec![
        (trial - 1, vec![part(1, vec!["fixture:old"])]),
        (
            trial,
            vec![
                part(2, vec!["fixture:x", "fixture:y"]),
                part(3, vec!["fixture:x"]),
            ],
        ),
    ];
    let comparison = compare(end, &attempts, &landings);
    assert_eq!(
        comparison.baseline,
        Numbers {
            batches: 1,
            items: 1,
            attempts: 1,
            red_trains: [0, 0, 1]
        }
    );
    assert_eq!(
        comparison.trial,
        Numbers {
            batches: 2,
            items: 2,
            attempts: 2,
            red_trains: [1, 0, 0]
        }
    );
    assert_eq!(comparison.trial.attempts_per_batch(), Some(1.0));
    assert_eq!(comparison.overlap, None);
}

#[test]
fn an_empty_capture_reports_unavailable_ratio_and_no_overlap() {
    let comparison = compare(2 * WINDOW_MS, &[], &vec![]);
    assert_eq!(
        comparison.baseline,
        Numbers {
            batches: 0,
            items: 0,
            attempts: 0,
            red_trains: [0; 3]
        }
    );
    assert_eq!(comparison.baseline, comparison.trial);
    assert_eq!(comparison.trial.attempts_per_batch(), None);
    let lines = render(&comparison);
    assert!(lines[0].contains("unavailable attempts per landed batch"));
    assert_eq!(lines.last().unwrap(), "trial overlap: none");
}
