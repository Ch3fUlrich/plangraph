use super::clock::FakeClock;
use super::config::Check;
use super::schedule::is_due;

#[test]
fn check_is_due_by_period_with_fake_clock() {
    let mut clock = FakeClock(10_000);
    let check = Check::test("feeder.error", 60);
    assert!(is_due(&clock, &check, None));
    assert!(!is_due(&clock, &check, Some(10_000)));
    clock.0 = 10_059;
    assert!(!is_due(&clock, &check, Some(10_000)));
    clock.0 = 10_060;
    assert!(is_due(&clock, &check, Some(10_000)));
}
