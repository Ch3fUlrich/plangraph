#![cfg(unix)]
use std::fs;
use std::process::Command;

#[test]
fn transcript_watchdog_reports_one_hit_without_credential_bytes() {
    let fixture = tempfile::tempdir().unwrap();
    let config = fixture.path().join("config");
    fs::create_dir(&config).unwrap();
    fs::write(config.join("fixture.key"), "fixture-key-remaining\n").unwrap();
    let transcript = fixture.path().join("transcript.jsonl");
    let scan = |offset: u64| {
        Command::new(env!("CARGO_BIN_EXE_pg-hook"))
            .arg("secret-watchdog")
            .arg(&config)
            .arg(&transcript)
            .args(["fixture-session", &offset.to_string()])
            .output()
            .unwrap()
    };

    fs::write(&transcript, "clean transcript\n").unwrap();
    let clean = scan(0);
    assert!(clean.status.success(), "{clean:?}");
    assert!(clean.stdout.is_empty());
    assert!(clean.stderr.is_empty());

    let prior = "clean transcript\nfixture-";
    fs::write(&transcript, format!("{prior}key-\nfixture-key-\n")).unwrap();
    let hit = scan(prior.len() as u64);
    assert!(hit.status.success(), "{hit:?}");
    assert_eq!(
        String::from_utf8(hit.stdout).unwrap(),
        "{\"file\":\"fixture.key\",\"session\":\"fixture-session\"}\n"
    );
    assert!(hit.stderr.is_empty());
    let caught_up = scan(fs::metadata(&transcript).unwrap().len());
    assert!(caught_up.status.success());
    assert!(caught_up.stdout.is_empty());
}
