use plangraph_cli::capabilities::check_text;
use std::fs;
use std::path::Path;
use std::process::Command;

/// A tree of files (`path` or `path=content`) and directories (`path/`), with `docs/a.md`.
fn tree(paths: &[&str]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for spec in paths.iter().chain(&["docs/a.md"]) {
        let (path, content) = spec.split_once('=').unwrap_or((spec, "x\n"));
        let full = dir.path().join(path);
        if path.ends_with('/') {
            fs::create_dir_all(&full).unwrap();
        } else {
            fs::create_dir_all(full.parent().unwrap()).unwrap();
            fs::write(&full, content.replace("\\n", "\n")).unwrap();
        }
    }
    dir
}

fn row(name: &str, owner: &str, language: &str, status: &str, extra: &str) -> String {
    format!(
        "[[capability]]\nname = \"{name}\"\nsummary = \"s\"\ndoc = \"docs/a.md\"\n\
         owner = \"{owner}\"\nlanguage = \"{language}\"\nstatus = \"{status}\"\n{extra}\n"
    )
}

fn problems(root: &Path, text: &str) -> Vec<String> {
    check_text(root, text).expect("the map parses")
}

#[test]
fn a_map_with_one_owner_per_capability_and_existing_paths_passes() {
    let dir = tree(&["rust/pg-x/src/lib.rs", "src/pkg/", "tools/t.py"]);
    let text = [
        row("x", "rust/pg-x/src/lib.rs", "rust", "live", ""),
        row(
            "pkg",
            "src/pkg",
            "python",
            "live",
            "twins = [\"rust/pg-x/src/lib.rs\"]",
        ),
        row(
            "tool",
            "tools/t.py",
            "python",
            "python-only",
            "entry_points = [\"tool:tools/t.py\"]",
        ),
        row(
            "ported",
            "rust/pg-x",
            "rust",
            "ported-python-dead",
            "retired = [\"src/old.py\"]",
        ),
    ]
    .concat();
    assert_eq!(problems(dir.path(), &text), Vec::<String>::new());
}

#[test]
fn two_rows_for_one_capability_are_two_live_owners() {
    let dir = tree(&["a.rs", "b.py"]);
    let text = [
        row("dup", "a.rs", "rust", "live", ""),
        row("dup", "b.py", "python", "live", ""),
    ]
    .concat();
    let found = problems(dir.path(), &text);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("dup"), "{found:?}");
    assert!(found[0].contains("two live owners"), "{found:?}");
    assert!(
        found[0].contains("a.rs") && found[0].contains("b.py"),
        "{found:?}"
    );
}

#[test]
fn a_missing_owner_twin_or_doc_path_is_refused() {
    let dir = tree(&["a.rs"]);
    let text = [
        row("gone", "src/gone.py", "python", "live", ""),
        row("twin", "a.rs", "rust", "live", "twins = [\"rust/none.rs\"]"),
        row("doc", "a.rs", "rust", "live", "").replace("docs/a.md", "docs/none.md"),
    ]
    .concat();
    let found = problems(dir.path(), &text);
    assert_eq!(found.len(), 3, "{found:?}");
    for path in ["src/gone.py", "rust/none.rs", "docs/none.md"] {
        assert!(
            found
                .iter()
                .any(|p| p.contains(path) && p.contains("does not exist")),
            "{path}: {found:?}"
        );
    }
}

#[test]
fn a_retired_path_that_still_exists_is_a_second_live_owner() {
    let dir = tree(&["rust/pg-x/src/lib.rs", "src/old.py"]);
    let text = row(
        "ported",
        "rust/pg-x/src/lib.rs",
        "rust",
        "ported-python-dead",
        "retired = [\"src/old.py\"]",
    );
    let found = problems(dir.path(), &text);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("src/old.py") && found[0].contains("still exists"));
}

#[test]
fn status_and_language_must_agree() {
    let dir = tree(&["a.rs", "b.py"]);
    let text = [
        row("rust-only", "a.rs", "rust", "python-only", ""),
        row(
            "dead-py",
            "b.py",
            "python",
            "ported-python-dead",
            "retired = [\"c.py\"]",
        ),
        row("no-retired", "a.rs", "rust", "ported-python-dead", ""),
        row("ext", "b.py", "rust", "live", ""),
    ]
    .concat();
    let found = problems(dir.path(), &text);
    assert_eq!(found.len(), 4, "{found:?}");
    for name in ["rust-only", "dead-py", "no-retired", "ext"] {
        assert!(
            found.iter().any(|p| p.starts_with(&format!("{name}:"))),
            "{name} not refused: {found:?}"
        );
    }
}

#[test]
fn a_path_outside_the_repository_is_refused() {
    let dir = tree(&["a.rs"]);
    let text = [
        row("abs", "/srv/outside.py", "python", "live", ""),
        row("up", "../a.rs", "rust", "live", ""),
    ]
    .concat();
    let found = problems(dir.path(), &text);
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(found.iter().all(|p| p.contains("not a repository path")));
}

#[test]
fn unknown_status_language_or_key_does_not_parse() {
    let dir = tree(&["a.rs"]);
    for text in [
        row("s", "a.rs", "rust", "shadow", ""),
        row("l", "a.rs", "go", "live", ""),
        row("k", "a.rs", "rust", "live", "owners = []"),
    ] {
        assert!(check_text(dir.path(), &text).is_err(), "{text}");
    }
}

#[test]
fn every_entry_point_in_the_tree_must_be_registered_once() {
    let dir = tree(&[
        "rust/pg-a/Cargo.toml=[package]\\nname = \"pg-a\"\\n\\n[[bin]]\\nname = \"pg-named\"\\npath = \"src/named.rs\"\\n",
        "rust/pg-a/src/main.rs",
        "rust/pg-a/src/named.rs",
        "rust/pg-a/src/bin/helper.rs",
        "rust/pg-a/src/bin/tool/main.rs",
        "rust/lib-only/Cargo.toml=[package]\\nname = \"lib-only\"\\n",
        "rust/lib-only/src/lib.rs",
        "tools/run.py",
        "tools/hooks/wrapper=#!/bin/sh\\n",
        "tools/data.toml",
        "tools/view.ts",
        "tools/launch.txt=#!/usr/bin/env node\\n",
        "deploy/omniroute/verify.mjs",
        "deploy/web/app.js",
        "deploy/systemd/x.service",
        "deploy/systemd/x.timer",
        "deploy/ctx/y.service.in",
        "deploy/systemd/README.md",
        "deploy/setup.sh",
        "pyproject.toml=[project]\\nname = \"p\"\\n[project.scripts]\\npg-tool = \"p.cli:main\"\\n",
    ]);
    let all = [
        "bin:pg-a",
        "bin:pg-named",
        "bin:helper",
        "bin:tool",
        "tool:tools/run.py",
        "tool:tools/hooks/wrapper",
        "unit:deploy/systemd/x.service",
        "unit:deploy/systemd/x.timer",
        "unit:deploy/ctx/y.service.in",
        "script:deploy/setup.sh",
        "tool:tools/view.ts",
        "tool:tools/launch.txt",
        "script:deploy/omniroute/verify.mjs",
        "script:deploy/web/app.js",
        "console:pg-tool",
    ];
    let list = |ids: &[&str]| {
        let quoted: Vec<String> = ids.iter().map(|id| format!("\"{id}\"")).collect();
        format!("entry_points = [{}]", quoted.join(", "))
    };
    let complete = row("a", "rust/pg-a", "rust", "live", &list(&all));
    assert_eq!(problems(dir.path(), &complete), Vec::<String>::new());

    let partial = row("a", "rust/pg-a", "rust", "live", &list(&all[1..]));
    let found = problems(dir.path(), &partial);
    assert_eq!(
        found,
        ["bin:pg-a: entry point is not registered in capabilities.toml"]
    );

    let mut extra = all.to_vec();
    extra.push("tool:tools/gone.py");
    let found = problems(
        dir.path(),
        &row("a", "rust/pg-a", "rust", "live", &list(&extra)),
    );
    assert_eq!(found, ["a: entry point tool:tools/gone.py does not exist"]);

    let twice = [
        row("a", "rust/pg-a", "rust", "live", &list(&all)),
        row(
            "b",
            "tools/run.py",
            "python",
            "live",
            &list(&["tool:tools/run.py"]),
        ),
    ]
    .concat();
    let found = problems(dir.path(), &twice);
    assert_eq!(found, ["tool:tools/run.py: registered by a and b"]);
}

#[test]
fn mcp_servers_and_their_tools_are_entry_points() {
    let dir = tree(&[
        ".mcp.json={\"mcpServers\": {\"ext\": {}, \"py-server\": {}}}",
        "src/pkg/mcp.py=SERVER_NAME = \"py-server\"\\nreply = {\"serverInfo\": {\"name\": SERVER_NAME}}\\n",
        "rust/pg-m/src/lib.rs=json!({\"serverInfo\": {\"name\": \"rs-server\"}, \"t\": [\"one\", \"two\"]})\\n",
        "tests/fixtures/py_tools.json=[{\"name\": \"show\"}, {\"name\": \"native\"}]",
    ]);
    let tables = "[mcp_tools]\next = \"external\"\n\
         py-server = { from = \"tests/fixtures/py_tools.json\", except = [\"native\"] }\n\
         rs-server = [\"one\", \"two\"]\n";
    let ids = "entry_points = [\"mcp:ext\", \"mcp:py-server\", \"mcp-tool:py-server/show\", \
         \"mcp:rs-server\", \"mcp-tool:rs-server/one\", \"mcp-tool:rs-server/two\"]";
    let text = format!("{}{tables}", row("m", "src/pkg", "python", "live", ids));
    assert_eq!(problems(dir.path(), &text), Vec::<String>::new());

    let missing_list = text.replace("rs-server = [\"one\", \"two\"]\n", "");
    let found = problems(dir.path(), &missing_list);
    assert!(
        found
            .iter()
            .any(|p| p == "mcp:rs-server: no [mcp_tools] entry names its tools"),
        "{found:?}"
    );

    let unknown_tool = text.replace("[\"one\", \"two\"]\n", "[\"one\", \"two\", \"three\"]\n");
    let found = problems(dir.path(), &unknown_tool);
    assert!(
        found
            .iter()
            .any(|p| p.contains("tool three is not in its source")),
        "{found:?}"
    );
}

#[test]
fn a_command_of_another_binary_exists_when_its_crate_quotes_it() {
    let dir = tree(&[
        "rust/pg-a/Cargo.toml=[package]\\nname = \"pg-a\"\\n",
        "rust/pg-a/src/main.rs=match verb { \"serve\" => 0, _ => 2 }\\n",
    ]);
    let ok = row(
        "a",
        "rust/pg-a",
        "rust",
        "live",
        "entry_points = [\"bin:pg-a\", \"cmd:pg-a serve\"]",
    );
    assert_eq!(problems(dir.path(), &ok), Vec::<String>::new());
    let gone = ok.replace("cmd:pg-a serve", "cmd:pg-a stop");
    assert_eq!(
        problems(dir.path(), &gone),
        ["a: entry point cmd:pg-a stop does not exist"]
    );
}

#[test]
fn every_plangraph_command_must_be_registered() {
    let dir = tree(&[
        "rust/plangraph-cli/Cargo.toml=[package]\\nname = \"plangraph-cli\"\\n\\n[[bin]]\\nname = \"plangraph\"\\npath = \"src/main.rs\"\\n",
        "rust/plangraph-cli/src/main.rs",
    ]);
    let found = problems(
        dir.path(),
        &row(
            "cli",
            "rust/plangraph-cli",
            "rust",
            "live",
            "entry_points = [\"bin:plangraph\"]",
        ),
    );
    assert!(
        found.contains(
            &"cmd:plangraph capabilities: entry point is not registered in capabilities.toml"
                .to_string()
        ),
        "{found:?}"
    );
    assert!(!found.iter().any(|p| p.starts_with("bin:")), "{found:?}");
}

#[test]
fn an_unknown_plangraph_command_prints_the_usage_before_reading_home() {
    let output = Command::new(env!("CARGO_BIN_EXE_plangraph"))
        .env_clear()
        .arg("no-such-command")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("usage: plangraph"));
}

#[test]
fn the_command_exits_zero_one_or_two() {
    let bin = env!("CARGO_BIN_EXE_plangraph");
    let dir = tree(&["a.rs"]);
    let run = |root: &Path| {
        Command::new(bin)
            .args(["capabilities", "check", "--root"])
            .arg(root)
            .output()
            .unwrap()
    };

    let missing = run(dir.path());
    assert_eq!(missing.status.code(), Some(2), "{missing:?}");

    fs::write(
        dir.path().join("capabilities.toml"),
        row("a", "a.rs", "rust", "live", ""),
    )
    .unwrap();
    let good = run(dir.path());
    assert_eq!(good.status.code(), Some(0), "{good:?}");
    assert!(String::from_utf8_lossy(&good.stdout).contains("1 capabilities"));

    fs::write(
        dir.path().join("capabilities.toml"),
        row("a", "gone.rs", "rust", "live", ""),
    )
    .unwrap();
    let bad = run(dir.path());
    assert_eq!(bad.status.code(), Some(1), "{bad:?}");
    assert!(String::from_utf8_lossy(&bad.stderr).contains("gone.rs"));
}
