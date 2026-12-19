use super::sandbox::{Sandbox, PROMPT, REMOTE, SID};
use serde_json::json;
use std::fs;

const STARTED: &str = "remote stdout\nfleet-launch: started 12345678-1234-1234-1234-123456789abc\n";

pub(super) fn check_mirror(s: &Sandbox, rust: bool) {
    fs::write(s.path("windows-kb"), "20971520\n").unwrap();
    let remote_spec = json!({
        "name":"writer", "session_name":"writer-0001", "seq":1,
        "session_id":SID, "host":"unexpected", "parent":"parent",
        "prompt_file":"remote-prompt.md"
    });
    fs::write(
        s.path("ssh.stdout"),
        format!("{STARTED}FLEET_REMOTE_SPEC={remote_spec}\n"),
    )
    .unwrap();
    fs::write(s.path("ssh.stderr"), "remote stderr\n").unwrap();
    let out = s
        .launch("writer")
        .args(["--host", REMOTE, "--parent", "parent"])
        .output()
        .unwrap();
    s.expect(&out, 0, STARTED, "remote stderr\n");
    assert_eq!(s.json("ssh.json")["payload"]["seq"], 1);
    assert_eq!(s.json("ssh.json")["payload"]["prompt"], PROMPT);
    let mut expected = remote_spec;
    expected["host"] = json!(REMOTE);
    if rust {
        expected["placement_reason"] =
            json!("explicit host; cpu_headroom load_per_core=0.12 psi_avg10=1.00 free_mb=20480");
    }
    assert_eq!(s.json("state/launch/writer.json"), expected);
    expected["prompt_file"] = json!(s.path("prompt"));
    assert_eq!(s.json("state/launch/sessions/writer-0001.json"), expected);
    assert_eq!(
        fs::read_to_string(s.path("state/launch/children/parent.txt")).unwrap(),
        "writer-0001\n"
    );
    assert!(!s.path("child.json").exists());

    fs::remove_file(s.path("prompt")).unwrap();
    fs::remove_file(s.path("ssh.json")).unwrap();
    let seq = fs::read_to_string(s.path("state/session-seq")).unwrap();
    let out = s
        .launch("writer")
        .args(if rust {
            vec!["--host", REMOTE]
        } else {
            vec!["--host", REMOTE, "--dry-run"]
        })
        .output()
        .unwrap();
    if rust {
        s.expect(
            &out,
            2,
            "",
            "fleet-launch: brief not found: [Errno 2] No such file or directory: '$ROOT/prompt'\n",
        );
        assert_eq!(
            fs::read_to_string(s.path("state/session-seq")).unwrap(),
            seq
        );
    } else {
        s.expect(&out, 2, "", "fleet-launch: host fixture-remote launch uncertain; do not retry: [Errno 2] No such file or directory: '$ROOT/prompt'\n");
    }
    assert!(!s.path("ssh.json").exists());
}
