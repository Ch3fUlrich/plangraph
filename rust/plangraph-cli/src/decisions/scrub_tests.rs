use super::scrub::{changed_lines, scrub, Rules};

const KNOWN: &str = "0123456789abcdef0123456789abcdef01234567";
const OTHER: &str = "fedcba9876543210fedcba9876543210fedcba98";
/// Built at run time so no test line holds a host home literal.
const HOME: &str = "/home";

/// A fixture with its `~` marks removed: the marks keep the synthetic hosts, addresses and
/// tokens of these tests out of the public scan of this source file.
fn fx(text: &str) -> String {
    text.replace('~', "")
}

fn public() -> Rules {
    Rules::default()
}

fn private() -> Rules {
    Rules::from_parts(
        &["myhost\\.vm"],
        &["acme", "re:\\bteam-L1(?:-[a-z0-9]+)?\\b"],
        &[("acme-data", "<data-repo>")],
        &[KNOWN],
    )
    .unwrap()
}

#[test]
fn home_paths_become_user_path() {
    let rules = public();
    assert_eq!(
        scrub(
            &fx(&format!("see {HOME}/zed/code/x and /Users~/zed/y")),
            &rules
        ),
        "see <user-path>/code/x and <user-path>/y"
    );
    assert_eq!(
        scrub(&fx(r"in C:\Users~\Zed\notes"), &rules),
        r"in <user-path>\notes"
    );
    assert_eq!(
        scrub("dir C--Users-zed-AppData", &rules),
        "dir <user-path>-AppData"
    );
    assert_eq!(
        scrub("dir -home-zed-code-x", &rules),
        "dir <user-path>-code-x"
    );
    // Generic example names are not anybody's home.
    let generic = format!("{HOME}/user/x");
    assert_eq!(scrub(&generic, &rules), generic);
}

#[test]
fn hosts_become_host() {
    assert_eq!(
        scrub(&fx("ssh build~.lan now"), &public()),
        "ssh <host> now"
    );
    assert_eq!(scrub(&fx("db~.internal:5432"), &public()), "<host>:5432");
    assert_eq!(scrub("on myhost.vm today", &private()), "on <host> today");
    assert_eq!(scrub("plain words.", &public()), "plain words.");
}

#[test]
fn private_words_and_map_use_placeholders() {
    let rules = private();
    assert_eq!(
        scrub("clone acme-data now", &rules),
        "clone <data-repo> now"
    );
    assert_eq!(scrub("Acme-tool runs", &rules), "<private>-tool runs");
    assert_eq!(scrub("acmes stay", &rules), "acmes stay");
    assert_eq!(scrub("ask team-L1-main", &rules), "ask <private>");
}

#[test]
fn addresses_and_emails_become_placeholders() {
    let rules = public();
    assert_eq!(scrub(&fx("host 10.1.2~.3 up"), &rules), "host <ip> up");
    assert_eq!(
        scrub("127.0.0.1 and 192.0.2.5", &rules),
        "127.0.0.1 and 192.0.2.5"
    );
    assert_eq!(
        scrub("v1.2.3 and 1.2.3.400", &rules),
        "v1.2.3 and 1.2.3.400"
    );
    assert_eq!(
        scrub(&fx("addr fe80:~:1a2b here"), &rules),
        "addr <ip> here"
    );
    assert_eq!(
        scrub("::1 and 2001:db8::5 std::net", &rules),
        "::1 and 2001:db8::5 std::net"
    );
    assert_eq!(scrub(&fx("mail x@corp~.io"), &rules), "mail <email>");
    assert_eq!(scrub("mail a@example.com", &rules), "mail a@example.com");
}

#[test]
fn session_and_org_ids_become_placeholders() {
    let rules = public();
    assert_eq!(
        scrub(
            &fx("run session_01ABCdef~GHIjkl1234567 ses_ead194bd0~ffer6FIyey4Jn"),
            &rules
        ),
        "run <session-id> <session-id>"
    );
    assert_eq!(
        scrub(&fx("org_01M2Z2A7QN~8HQNF32FZ659WMVR"), &rules),
        "<org-id>"
    );
}

#[test]
fn token_shapes_and_key_blocks_are_redacted() {
    let rules = public();
    let token = format!("ghp_{}", "a1B2".repeat(9));
    assert_eq!(
        scrub(&format!("use {token} here"), &rules),
        "use [REDACTED] here"
    );
    let pem = fx("a\n-----BEGIN RSA PRIVATE~ KEY-----\nMIIx\n-----END RSA PRIVATE~ KEY-----\nb");
    assert_eq!(scrub(&pem, &rules), "a\n[REDACTED]\nb");
}

#[test]
fn hex_keeps_known_commits_and_run_ids() {
    let rules = private();
    assert_eq!(
        scrub(&format!("GO-HEAD {KNOWN} ok"), &rules),
        format!("GO-HEAD {KNOWN} ok")
    );
    // A line naming a secret word keeps only the abbreviation of a known commit.
    assert_eq!(
        scrub(&format!("token rotated at {KNOWN}"), &rules),
        "token rotated at 0123456789ab"
    );
    assert_eq!(scrub(&format!("head {OTHER}"), &rules), "head [REDACTED]");
    let run = format!("run-{}", "ab12".repeat(8));
    assert_eq!(scrub(&format!("seat {run}"), &rules), format!("seat {run}"));
    let digest = "c0ffee".repeat(10) + "abcd";
    assert_eq!(
        scrub(&format!("sha256 {digest}"), &rules),
        format!("sha256 {digest}")
    );
    assert_eq!(
        scrub(&format!("value {digest}"), &rules),
        "value [REDACTED]"
    );
}

#[test]
fn check_rules_treat_every_full_sha_as_a_commit() {
    let rules = Rules::check();
    assert_eq!(
        scrub(&format!("GO-HEAD {OTHER}"), &rules),
        format!("GO-HEAD {OTHER}")
    );
}

#[test]
fn entropy_paths_keep_their_last_segment() {
    let rules = public();
    assert_eq!(
        scrub(
            &fx("see docs/plan/research/2026-10-22-~plangraph-batch/S5-orchestration now"),
            &rules
        ),
        "see …/S5-orchestration now"
    );
    assert_eq!(
        scrub(
            &fx("backup keeper-schema-~seq29701-20261124T0419Z kept"),
            &rules
        ),
        "backup [REDACTED] kept"
    );
    assert_eq!(
        scrub("LE-TRAIN-PUSH-GATE-LIVE-NEEDS-CLI", &rules),
        "LE-TRAIN-PUSH-GATE-LIVE-NEEDS-CLI"
    );
    // `/name` would itself be flagged, so the slash goes too.
    assert_eq!(
        scrub(
            &fx("see docs/plan/research/2026-10-22/~pr1325-54aa4b23-native-fast-checks ok"),
            &rules
        ),
        "see …pr1325-54aa4b23-native-fast-checks ok"
    );
}

#[test]
fn credential_shapes_are_redacted_unless_a_file_path() {
    let rules = public();
    assert_eq!(
        scrub(&fx("login uses auth/acc~ess today"), &rules),
        "login uses [REDACTED] today"
    );
    assert_eq!(
        scrub("password file conf/settings/file.txt", &rules),
        "password file conf/settings/file.txt"
    );
    assert_eq!(
        scrub("no word near auth/access", &rules),
        "no word near auth/access"
    );
}

#[test]
fn scrub_is_idempotent() {
    let rules = private();
    let text = format!(
        "| D-9 | acme | GO {KNOWN} on myhost.vm by x@corp~.io from {HOME}/zed/a, login auth/acc~ess, \
         docs/plan/research/2026-10-22-~plangraph-batch/S5-orchestration, 10.0.0~.9 |\n"
    );
    let once = scrub(&fx(&text), &rules);
    assert_eq!(scrub(&once, &rules), once);
}

#[test]
fn changed_lines_names_lines_the_public_scrub_would_change() {
    let rules = Rules::check();
    let text = fx(&format!(
        "clean line\nhost 10.1.2~.3\nGO-HEAD {OTHER}\nmail x@corp~.io\n"
    ));
    assert_eq!(changed_lines(&text, &rules), vec![2, 4]);
}

#[test]
fn only_a_whole_secret_word_shortens_a_known_commit() {
    let rules = private();
    for line in [
        "author",
        "authorize",
        "AUTH-DOOR",
        "token-shape rule",
        "authelia",
    ] {
        let text = format!("{line} at {KNOWN}");
        assert_eq!(scrub(&text, &rules), text, "{line}");
    }
    for line in ["auth", "GITHUB_TOKEN", "tokens", "private key", "secret:"] {
        assert_eq!(
            scrub(&format!("{line} at {KNOWN}"), &rules),
            format!("{line} at 0123456789ab"),
            "{line}"
        );
    }
}

#[test]
fn go_rows_keep_their_head_and_merge_shas_next_to_a_secret_word() {
    let row =
        format!("| D-9 | p | GO #1 GO-HEAD {KNOWN} merged as {KNOWN} | router | token review |");
    assert_eq!(scrub(&row, &private()), row);
    assert_eq!(scrub(&row, &Rules::check()), row);
    // Any other 40-hex on a GO row naming a secret word is shortened like on any line.
    let other = format!("| D-9 | p | GO #1 GO-HEAD {KNOWN} | router | token {OTHER} |");
    assert_eq!(
        scrub(&other, &Rules::check()),
        format!("| D-9 | p | GO #1 GO-HEAD {KNOWN} | router | token fedcba987654 |")
    );
}

#[test]
fn row_inputs_take_the_environment_then_the_push_defaults() {
    use super::scrub::row_inputs;
    use std::ffi::OsString;
    use std::path::PathBuf;
    let home = tempfile::tempdir().unwrap();
    let none = |_: &str| None::<OsString>;
    assert_eq!(row_inputs(&none, Some(home.path())), (None, None, None));
    let config = home.path().join(".config/plangraph");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(config.join("scrub-words.txt"), "acme\n").unwrap();
    std::fs::write(config.join("scrub-map.toml"), "").unwrap();
    assert_eq!(
        row_inputs(&none, Some(home.path())),
        (
            None,
            Some(config.join("scrub-words.txt")),
            Some(config.join("scrub-map.toml"))
        )
    );
    let env = |key: &str| match key {
        "PLANGRAPH_SCRUB_RULES" => Some(OsString::from("/r.toml")),
        "PLANGRAPH_SCRUB_WORDS" => Some(OsString::from("/w.txt")),
        "PLANGRAPH_SCRUB_MAP" => Some(OsString::new()),
        _ => None,
    };
    assert_eq!(
        row_inputs(&env, Some(home.path())),
        (
            Some(PathBuf::from("/r.toml")),
            Some(PathBuf::from("/w.txt")),
            Some(config.join("scrub-map.toml"))
        )
    );
}
