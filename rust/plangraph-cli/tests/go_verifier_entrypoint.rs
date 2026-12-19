use std::{
    env, fs,
    io::Write,
    process::{Command, Stdio},
};

#[path = "../../test_support/python.rs"]
mod test_python;
/// Keeper refuses unavailable or invalid parser replies and ignores PATH lookup.
#[test]
fn keeper_go_parser_uses_the_configured_binary_and_fails_closed() {
    let output = test_python::command()
        .env("PG_KEEPER_POLICY_BIN", env!("CARGO_BIN_EXE_plangraph"))
        .args([
            "-c",
            r#"
import shutil
import os
import subprocess
from unittest.mock import patch
from plangraph.keeper.store_waiver import _go_statement

with patch.object(shutil, 'which', side_effect=AssertionError('consulted PATH')):
    assert _go_statement('NO GO') is None
    assert _go_statement('(18:30Z) GO #12') == 'GO #12'

for failure in [FileNotFoundError('missing'), subprocess.TimeoutExpired('parser', 10),
                subprocess.CalledProcessError(1, 'parser')]:
    with patch.object(subprocess, 'run', side_effect=failure):
        assert _go_statement('GO #12') is None
for invalid in [b'bad-json', b'{}', b'true']:
    with patch.object(subprocess, 'run', return_value=subprocess.CompletedProcess([], 0, invalid)):
        assert _go_statement('GO #12') is None
with patch.dict(os.environ, PG_KEEPER_POLICY_BIN='relative-parser'), \
     patch.object(subprocess, 'run', side_effect=AssertionError('ran a relative parser')):
    assert _go_statement('GO #12') is None
"#,
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A companion ruling cannot supply a head to the accepted GO when checking a merged part.
#[test]
fn keeper_merged_part_ignores_sibling_rulings() {
    let output = test_python::command()
        .env("PG_KEEPER_POLICY_BIN", env!("CARGO_BIN_EXE_plangraph"))
        .args([
            "-c",
            r#"
from plangraph.keeper.store_runs import RunsMixin

class NoProof:
    def _adapter(self, name):
        raise AssertionError('checked a proof without a GO-HEAD in the accepted statement')

row = 'RULINGS (1) GO aaaaaaaa; Batch 3, part head bbbbbbbb (2) NO GO; GO-HEAD ' + 'f' * 40
assert RunsMixin._merged_go_part(NoProof(), {}, row) is None
"#,
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
#[test]
fn fleet_helper_configures_the_built_keeper_policy_binary() {
    let action = include_str!("../../../.github/actions/fleet-helper/action.yml");
    assert!(action.contains("test -x \"$dir/plangraph\""));
    assert!(action.contains("PG_KEEPER_POLICY_BIN=$dir/plangraph"));
    assert!(action.contains("PLANGRAPH_BIN=$dir/plangraph"));
}

/// CI uses the Rust verifier as the sole implementation of landing verification.
#[test]
fn landing_verification_has_one_entrypoint() {
    // Resolve from the crate's working directory when Cargo reuses a shared test binary.
    let root = env::current_dir().unwrap().join("../..");
    let workflow = fs::read_to_string(root.join(".github/workflows/tests.yml")).unwrap();
    assert!(workflow.contains("-- land-train go-verify --evidence"));

    assert!(
        !root
            .join("src/plangraph/prmgmt/decision.py")
            .try_exists()
            .unwrap(),
        "the legacy Python landing verifier still exists"
    );
}

/// The command returns the exact ruling, or JSON null for an ambiguous row.
#[test]
fn go_statement_cli_returns_one_ruling_as_json() {
    for flags in [&[][..], &["--json"][..]] {
        assert_go_statement_json(flags);
    }
}

/// Exercise the keeper caller with a trusted binary, a broken one, and a PATH-only binary.
#[test]
fn keeper_go_statement_fails_closed_when_the_native_parser_is_unavailable() {
    let home = tempfile::tempdir().unwrap();
    let native = std::path::Path::new(env!("CARGO_BIN_EXE_plangraph"));
    let path = std::env::join_paths(std::iter::once(native.parent().unwrap().to_owned()).chain(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
    ))
    .unwrap();
    for (binary, expected) in [
        (native.to_owned(), "\"GO #12\""),
        (home.path().join("missing"), "null"),
        (std::env::current_exe().unwrap(), "null"),
    ] {
        let answer = test_python::command()
            .args([
                "-c",
                "import json; from plangraph.keeper.store_waiver import _go_statement; print(json.dumps(_go_statement('GO #12')))",
            ])
            .env("HOME", home.path())
            .env("PATH", &path)
            .env("PG_KEEPER_POLICY_BIN", binary)
            .output()
            .unwrap();
        assert!(
            answer.status.success(),
            "{}",
            String::from_utf8_lossy(&answer.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&answer.stdout).trim(), expected);
    }
}

/// A large log of ordinary decisions should only start the parser for possible GO rows.
#[test]
fn keeper_go_statement_only_launches_for_possible_go_rows() {
    let binary = env!("CARGO_BIN_EXE_plangraph");
    let answer = test_python::command()
        .args([
            "-c",
            r#"
import json, subprocess
from unittest.mock import patch
from plangraph.keeper.store_waiver import _go_statement
cells = ['premise changed'] * 7000 + ['GO #7', '(18:30Z) GO #8', 'RULINGS (1) GO #9']
with patch.object(subprocess, 'run', wraps=subprocess.run) as parse:
    rows = list(map(_go_statement, cells))
    print(json.dumps([parse.call_count, [row for row in rows if row is not None]]))
"#,
        ])
        .env("PG_KEEPER_POLICY_BIN", binary)
        .output()
        .unwrap();
    assert!(
        answer.status.success(),
        "{}",
        String::from_utf8_lossy(&answer.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&answer.stdout).unwrap(),
        serde_json::json!([3, ["GO #7", "GO #8", "GO #9"]])
    );
}

/// Exercise the keeper invocation and the explicit JSON flag against the same cases.
fn assert_go_statement_json(flags: &[&str]) {
    for (input, expected) in [
        ("(~18:3xZ, date -u) GO #12\n", Some("GO #12\n")),
        ("RULINGS (1) (2) GO #12 (3) NO GO", Some("GO #12")),
        ("RULINGS (1) GO #12 (2) GO #13", None),
        (" GO #12", None),
    ] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_plangraph"))
            .arg("go-statement")
            .args(flags)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let actual = serde_json::from_slice::<Option<String>>(&output.stdout).unwrap();
        assert_eq!(actual.as_deref(), expected, "{input:?}");
    }
}

/// Read a whole decisions document through one CLI invocation.
#[test]
fn go_statement_cli_batches_decisions_by_id() {
    let head = "ABCDEF0123456789ABCDEF0123456789ABCDEF01";
    let document = format!(
        "| ID | Project | Decision |\n\
         | D-001 | demo | (~18:3xZ, date -u) GO demo PR #12; GO-HEAD {head}; GO-KEYS [demo:A, demo:B] |\n\
         | D-2 | demo | RULINGS (1) NO GO (2) GO abcdef12 |\n\
         | D-3 | demo | RULINGS (1) GO #12 (2) GO #13 |\n\
         | D-4 | demo | GO #12 |\n\
         | D-004 | demo | NO GO |\n\
         ```markdown\n| D-5 | demo | GO #12 |\n```\n\
         | D-6 | demo | GO #12; GO-HEAD {head}; Batch 4, part head abcdef12, keys [demo:A]; GO-KEYS [demo:A, broken] |\n\
         | D-7 | demo | GO #12; GO-HEAD {head}; GO-HEAD {head} |\n\
         | D-8 | demo | (18:3xZ, date -u 18:30Z) GO #12 |\n"
    );
    let rows = document_go_rows(&document);
    assert_eq!(
        rows,
        serde_json::json!({
            "D-1": {
                "statement": format!("GO demo PR #12; GO-HEAD {head}; GO-KEYS [demo:A, demo:B]"),
                "prefix": "(~18:3xZ, date -u)",
                "keys": ["demo:A", "demo:B"],
                "pr": 12,
                "pr_project": "demo",
                "head": head.to_lowercase(),
            },
            "D-2": {
                "statement": "GO abcdef12", "prefix": null, "keys": null,
                "pr": null, "pr_project": null, "head": null,
            },
            "D-6": {
                "statement": format!("GO #12; GO-HEAD {head}; Batch 4, part head abcdef12, keys [demo:A]; GO-KEYS [demo:A, broken]"),
                "prefix": null, "keys": [], "pr": 12, "pr_project": null,
                "head": head.to_lowercase(),
            },
            "D-7": {
                "statement": format!("GO #12; GO-HEAD {head}; GO-HEAD {head}"),
                "prefix": null, "keys": null, "pr": 12, "pr_project": null, "head": null,
            },
        })
    );
}

/// Run the shared keeper GO-row table against the document parser in one call.
#[test]
fn go_statement_document_matches_shared_go_row_fixtures() {
    let table: serde_json::Value =
        serde_json::from_str(include_str!("../../../tests/fixtures/go_row_prefixes.json")).unwrap();
    let cases = table["rows"].as_array().unwrap();
    let mut document = String::new();
    for (index, case) in cases.iter().enumerate() {
        let decision = case["row"]
            .as_str()
            .unwrap()
            .replace("{head}", &"a".repeat(40));
        document.push_str(&format!("| D-{index} | demo | {decision} |\n"));
    }
    let rows = document_go_rows(&document);
    for (index, case) in cases.iter().enumerate() {
        let id = format!("D-{index}");
        let row = rows.get(&id);
        match case["reason"].as_str() {
            Some("go_row_not_go") => assert!(row.is_none(), "{}", case["name"]),
            Some("go_row_key_token" | "go_row_keys_malformed") => {
                assert_eq!(
                    row.unwrap()["keys"],
                    serde_json::json!([]),
                    "{}",
                    case["name"]
                );
            }
            None => {
                assert_eq!(case["accept"], true);
                let keys = &row.unwrap()["keys"];
                if case["row"].as_str().unwrap().contains("GO-KEYS") {
                    assert_eq!(
                        keys,
                        &serde_json::json!(["plangraph:A", "plangraph:WS-WORK-DRIVES"])
                    );
                } else {
                    assert!(keys.is_null());
                }
            }
            Some(reason) => panic!("unhandled fixture verdict {reason}"),
        }
    }
}

/// Read the document through the Cargo-built command and decode its JSON output.
fn document_go_rows(document: &str) -> serde_json::Value {
    let mut child = Command::new(env!("CARGO_BIN_EXE_plangraph"))
        .args(["go-statement", "--document"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(document.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}
