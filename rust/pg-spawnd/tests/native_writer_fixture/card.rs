use serde_json::json;
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};

/// Supply the integration fixture's explicitly pinned card to its Python launcher.
#[test]
fn emit_card() {
    let Ok(kind) = std::env::var("FIXTURE_CARD_KIND") else {
        return;
    };
    let root = PathBuf::from(std::env::var_os("FIXTURE_DIR").unwrap());
    let mut card = json!({
        "run_kind": "native-codex",
        "repo": root.join("checkout"),
        "base_ref": "refs/heads/main",
        "base_reason": "Exercise native writer lifecycle against pushed and host-local fixture refs",
        "item_key": "demo:FIXTURE",
        "review_leg": "claude-sonnet-5-5-high",
        "review_override_reason": "D-6550 fixture credential review",
    });
    match kind.as_str() {
        "writer-lifecycle" => {}
        "stale" | "writer" => {
            let review = root.join("review");
            card["review_dir"] = json!(review);
            card["writer_status_path"] = json!(review.join(format!("{kind}.txt")));
        }
        _ => panic!("unknown native writer card fixture {kind}"),
    }
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "{card}").unwrap();
    stdout.flush().unwrap();
    // Keep the JSON as the last line by exiting before libtest prints its footer.
    std::process::exit(0);
}

/// Publish typed item dispositions and the slice fixture's current or intentionally stale head.
#[test]
fn write_status() {
    let Ok(mode) = std::env::var("FIXTURE_STATUS_MODE") else {
        return;
    };
    let cwd = std::env::current_dir().unwrap();
    let record: serde_json::Value =
        serde_json::from_slice(&fs::read(cwd.parent().unwrap().join("record.json")).unwrap())
            .unwrap();
    let head = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .output()
        .unwrap();
    assert!(head.status.success(), "{head:?}");
    let head = String::from_utf8(head.stdout).unwrap();
    let head = head.trim();
    let mut text = String::new();
    for key in record["item_keys"].as_array().unwrap() {
        text.push_str(&format!("DONE {} {head}\n", key.as_str().unwrap()));
    }
    let reported_head = if mode == "stale" {
        "0000000000000000000000000000000000000000"
    } else {
        head
    };
    text.push_str(&format!(
        "batch DONE\nHEAD: {reported_head}\nREVIEW: none\nVERDICT: REQUEST_CHANGES\n"
    ));
    let status = Path::new(record["writer_status_path"].as_str().unwrap());
    fs::create_dir_all(status.parent().unwrap()).unwrap();
    fs::write(status, text).unwrap();
}
