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

#[cfg(unix)]
#[test]
fn unreadable_credential_does_not_suppress_other_alerts() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = tempfile::tempdir().unwrap();
    let config = fixture.path().join("config");
    fs::create_dir(&config).unwrap();
    let unreadable = config.join("unreadable.key");
    fs::write(&unreadable, "fixture-untouched").unwrap();
    fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::File::open(&unreadable).is_ok() {
        eprintln!("SKIP unreadable credential fixture: effective user can read mode 000");
        return;
    }
    fs::write(config.join("readable.token"), "fixture-token-suffix").unwrap();
    let transcript = fixture.path().join("transcript.jsonl");
    fs::write(&transcript, "fixture-toke\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_pg-hook"))
        .arg("secret-watchdog")
        .arg(&config)
        .arg(&transcript)
        .args(["fixture-session", "0"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "{\"file\":\"readable.token\",\"session\":\"fixture-session\"}\n"
    );
    let diagnostic = String::from_utf8(output.stderr).unwrap();
    assert!(diagnostic.contains("unreadable.key"), "{diagnostic}");
    assert!(!diagnostic.contains("fixture-untouched"), "{diagnostic}");
}
