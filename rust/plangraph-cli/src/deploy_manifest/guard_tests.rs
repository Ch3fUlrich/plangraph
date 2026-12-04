use super::fleet_view::{Classification, FleetView, HostView};
use super::guard::{check, parse_exceptions};
use super::ledger::Ledger;
use super::live::Live;
use serde_json::json;

const NOW: i64 = 1_798_496_000;

fn ledger() -> Ledger {
    serde_json::from_value(json!({
        "schema":1, "host":"sample", "written_at":NOW, "rows":[
            {"key":"unit:sample","state":"stale","reason":"old artifact","not_live_since":NOW-86_400}
        ]
    })).unwrap()
}

fn view(ledger: &Ledger, class: Classification) -> FleetView<'_> {
    FleetView {
        hosts: vec![HostView {
            host: "sample".into(),
            class,
            candidate: Some("sample.json"),
            ledger: Some(ledger),
        }],
    }
}

#[test]
fn guard_refuses_after_one_second_past_twenty_four_hours() {
    let mut ledger = ledger();
    let counted =
        |ledger: &Ledger, now| check(Some(&view(ledger, Classification::Counted)), &[], now);
    assert!(counted(&ledger, NOW).is_empty());
    let result = counted(&ledger, NOW + 1);
    assert_eq!(result[0].code, "deploy_not_live");
    assert!(result[0].detail.contains("sample"));
    ledger.rows[0].not_live_since = Some(NOW + 2);
    assert_eq!(counted(&ledger, NOW)[0].code, "deploy_not_live");
    ledger.rows[0].not_live_since = None;
    assert_eq!(counted(&ledger, NOW)[0].code, "deploy_not_live");
    ledger.rows[0].entry.state = Live::Unknown;
    assert_eq!(counted(&ledger, NOW)[0].code, "deploy_not_live");
}

#[test]
fn guard_expires_exact_entry_exception_at_utc_midnight() {
    let policy = "[[exception]]\nentry='unit:sample'\nuntil='2026-12-31'\ndecision='D-1234'\nreason='fixture'\n";
    let midnight = chrono::NaiveDate::from_ymd_opt(2027, 1, 1)
        .unwrap()
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_utc()
        .timestamp();
    let exceptions = parse_exceptions(policy).unwrap();
    let mut ledger = ledger();
    ledger.written_at = midnight - 1;
    ledger.rows[0].not_live_since = Some(midnight - 90_000);
    let mut other = ledger.rows[0].clone();
    other.entry.key = "unit:sample-other".into();
    ledger.rows.push(other);
    let view = view(&ledger, Classification::Counted);
    let before = check(Some(&view), &exceptions, midnight - 1);
    assert_eq!(before.len(), 1);
    assert!(before[0].detail.contains("sample-other"));
    assert_eq!(check(Some(&view), &exceptions, midnight).len(), 2);
    for invalid in [
        policy.replace("2026-12-31", "2026-2-30"),
        policy.replace("D-1234", "D-none"),
        format!("{policy}{policy}"),
        policy.replace("reason='fixture'", "reason=' '"),
    ] {
        assert!(parse_exceptions(&invalid).is_err(), "{invalid}");
    }
    let extra = parse_exceptions(&format!("{policy}allow_hosts=true\n")).unwrap_err();
    assert!(extra.contains("allow_hosts"));
}

#[test]
fn guard_refuses_missing_stale_outdated_and_unknown_fleets() {
    assert_eq!(check(None, &[], NOW)[0].code, "deploy_hosts_unknown");
    assert_eq!(
        check(Some(&FleetView { hosts: vec![] }), &[], NOW)[0].code,
        "deploy_hosts_unknown"
    );
    for (class, code) in [
        (Classification::Missing, "deploy_ledger_missing"),
        (Classification::Stale, "deploy_ledger_stale"),
        (Classification::Outdated, "deploy_ledger_outdated"),
    ] {
        let mut ledger = ledger();
        ledger.rows[0].entry.state = Live::Live;
        let result = check(Some(&view(&ledger, class)), &[], NOW);
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].code, code);
        assert!(result[0].detail.contains("sample"));
    }
}
