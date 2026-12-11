//! Detect direct fixture copies and narrowly exempt data readers and production installers.

pub(super) fn unapproved_copy(path: &str, lines: &[&str]) -> bool {
    let first = lines[0];
    copies_a_file(first)
        && (first.match_indices("fs::copy(").nth(1).is_some()
            || !copy_is_not_an_executable(path, &statement(lines)))
}

/// `fs::copy` publishes a second copy of a file, mode included, without the shared writer's atomic rename.
fn copies_a_file(line: &str) -> bool {
    !line.trim_start().starts_with("//") && line.contains("fs::copy(")
}

/// The code of the statement that starts at the first line, up to its `;`, without line or block comments.
fn statement(lines: &[&str]) -> String {
    let mut text = String::new();
    let mut depth = 0usize; // Rust block comments nest
    for line in lines {
        let mut code = String::new();
        let mut rest: &str = line;
        loop {
            let (open, close) = (rest.find("/*"), rest.find("*/"));
            if depth > 0 {
                match (open, close) {
                    (Some(o), c) if c.is_none_or(|c| o < c) => {
                        depth += 1;
                        rest = &rest[o + 2..];
                    }
                    (_, Some(c)) => {
                        depth -= 1;
                        rest = &rest[c + 2..];
                    }
                    _ => break,
                }
            } else {
                match (rest.find("//"), open) {
                    (Some(l), b) if b.is_none_or(|b| l < b) => {
                        code.push_str(&rest[..l]);
                        break;
                    }
                    (_, Some(b)) => {
                        code.push_str(&rest[..b]);
                        rest = &rest[b + 2..];
                        depth = 1;
                    }
                    _ => {
                        code.push_str(rest);
                        break;
                    }
                }
            }
        }
        if let Some(end) = code.find(';') {
            text.push_str(&code[..=end]);
            break;
        }
        text.push_str(&code);
        text.push(' ');
    }
    text
}

/// The first two arguments of the first `fs::copy(`, split at the top-level comma.
fn copy_arguments(statement: &str) -> (&str, &str) {
    let Some(start) = statement.find("fs::copy(").map(|at| at + "fs::copy(".len()) else {
        return ("", "");
    };
    let (mut depth, mut quoted, mut comma) = (0, false, None);
    for (offset, ch) in statement[start..].char_indices() {
        let at = start + offset;
        match ch {
            '"' => quoted = !quoted,
            '(' | '[' | '{' if !quoted => depth += 1,
            ')' | ']' | '}' if !quoted => {
                if depth == 0 {
                    return match comma {
                        Some(first) => (&statement[start..first], &statement[first + 1..at]),
                        None => (&statement[start..at], ""),
                    };
                }
                depth -= 1;
            }
            ',' if !quoted && depth == 0 && comma.is_none() => comma = Some(at),
            _ => {}
        }
    }
    (&statement[start..], "")
}

/// Copies that are production code or data no test executes. A copied executable belongs on
/// `write_executable(path, fs::read(source))`; a data exemption names the copied file, so the executable
/// copy next to it is still refused.
fn copy_is_not_an_executable(path: &str, statement: &str) -> bool {
    let (source, destination) = copy_arguments(statement);
    let args = (
        source.trim(),
        destination.trim().trim_end_matches(',').trim_end(),
    );
    match path {
        // Production installers and mirrors.
        "pg-hook/src/commit_msg.rs" => matches!(
            args,
            (
                r#"root.join("tools/ci_commit_gate.py")"#,
                r#"hooks.join(".commit-msg-gate")"#
            ) | ("&executable", "&destination")
                | ("&executable", "&pre_commit")
        ),
        // The copied file is the checkout's git index, data the recovery check reads.
        "pg-repo-sync/src/preserve.rs" => args == ("&path", "&alternate"),
        "pg-ctx/src/mirror_backend.rs" => args == ("entry.path()", "target"),
        "pg-hook/tests/status_files.rs" => {
            args == (r#"source.join(".gitignore")"#, r#"root.join(".gitignore")"#)
        }
        "pg-keeper-backup/tests/units.rs" => {
            args == (
                r#"unit_dir().join("pg-keeper-backup.timer")"#,
                r#"tmp.path().join("pg-keeper-backup.timer")"#,
            )
        }
        // The lock file is data the admission probe reads, not an executable.
        "worker/tests/admission_policy_guard.rs" => {
            args == (
                r#"worker.join("Cargo.lock")"#,
                r#"probe.path().join("Cargo.lock")"#,
            )
        }
        "pg-spawnd/tests/toolchain_pin.rs" => {
            args == (
                r#"root.join("rust-toolchain.toml")"#,
                r#"fixture.path().join("checkout/rust-toolchain.toml")"#,
            )
        }
        // The helper reads the mirrored JSON run record.
        "pg-spawnd/src/cli_review_tests.rs" => args == ("record", r#"mirror.join("record.json")"#),
        // The hook runs the copied Python module through the interpreter.
        "pg-hook/tests/commit_message.rs" => {
            args == (
                r#"Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/ci_commit_gate.py")"#,
                r#"tools.join("ci_commit_gate.py")"#,
            ) || args
                == (
                    r#"tools.join(file)"#,
                    r#"root.join("tools").join(file)"#,
                )
        }
        "pg-hook/tests/git_install.rs" => {
            args == (
                r#"source.join("tools/ci_commit_gate.py")"#,
                r#"root.join("tools/ci_commit_gate.py")"#,
            )
        }
        // The host-check fixture compares synthetic hook contents byte for byte.
        "plangraph-cli/tests/landing_hosts.rs" => matches!(
            args,
            (r#"source_hooks.join("pre-push")"#, "&hook")
                | (
                    r#"checkout.root.join("tools/hooks/pre-push")"#,
                    "&checkout.hook"
                )
        ),
        _ => false,
    }
}

#[test]
fn recognizes_file_copies() {
    for copy in [
        "fs::copy(env!(\"CARGO_BIN_EXE_tool\"), &tool).unwrap();",
        "    std::fs::copy(",
    ] {
        assert!(copies_a_file(copy), "{copy}");
    }
    for other in [
        "fs::copy_dir(a, b)",
        "let copy = 1;",
        "// fs::copy is banned",
    ] {
        assert!(!copies_a_file(other), "{other}");
    }
}

#[test]
fn a_data_copy_exemption_does_not_cover_an_executable_copy_in_the_same_file() {
    let path = "pg-hook/tests/commit_message.rs";
    let executable =
        "std::fs::copy(env!(\"CARGO_BIN_EXE_commit-msg\"), hooks.join(\"commit-msg\")).unwrap();";
    let data = statement(&[
        "    std::fs::copy(",
        "        Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"../../tools/ci_commit_gate.py\"),",
        "        tools.join(\"ci_commit_gate.py\"),",
        "    )",
        "    .unwrap();",
    ]);
    assert!(!copy_is_not_an_executable(path, executable));
    assert!(copy_is_not_an_executable(path, &data));
}

#[test]
fn a_comment_naming_a_data_file_does_not_exempt_an_executable_copy() {
    let path = "pg-hook/tests/commit_message.rs";
    for lines in [
        vec!["std::fs::copy(env!(\"CARGO_BIN_EXE_commit-msg\"), hook).unwrap(); // ci_commit_gate.py"],
        vec!["std::fs::copy(env!(\"CARGO_BIN_EXE_commit-msg\"), hook)", "// ci_commit_gate.py", ".unwrap();"],
        vec!["std::fs::copy(env!(\"CARGO_BIN_EXE_commit-msg\"), hook).unwrap();", "let gate = \"ci_commit_gate.py\";"],
    ] {
        assert!(!copy_is_not_an_executable(path, &statement(&lines)), "{lines:?}");
    }
    let changed = statement(&["std::fs::copy(tools.join(\"ci_commit_gate.py\"), to).unwrap();"]);
    assert!(!copy_is_not_an_executable(path, &changed));
}

#[test]
fn only_the_copied_source_can_name_a_data_file() {
    let path = "pg-hook/tests/commit_message.rs";
    for lines in [
        vec!["std::fs::copy(env!(\"CARGO_BIN_EXE_commit-msg\"), tools.join(\"ci_commit_gate.py\")).unwrap();"],
        vec!["std::fs::copy(env!(\"CARGO_BIN_EXE_commit-msg\"), hook).unwrap(); /* ci_commit_gate.py */"],
        vec!["std::fs::copy(env!(\"CARGO_BIN_EXE_commit-msg\"), /* ci_commit_gate.py */ hook).unwrap();"],
        vec!["std::fs::copy(env!(\"CARGO_BIN_EXE_commit-msg\"), hook)", "/* the", "ci_commit_gate.py", "*/ .unwrap();"],
    ] {
        assert!(!copy_is_not_an_executable(path, &statement(&lines)), "{lines:?}");
    }
    let data = statement(&[
        "std::fs::copy(root.join(\"tools\").join(\"ci_commit_gate.py\"), to).unwrap();",
    ]);
    assert!(!copy_is_not_an_executable(path, &data));
}

#[test]
fn a_nested_block_comment_hides_nothing_from_the_copied_source() {
    let path = "pg-hook/tests/commit_message.rs";
    let nested = statement(&[
        "std::fs::copy(env!(\"CARGO_BIN_EXE_commit-msg\"), /* outer /* inner */ ci_commit_gate.py */ hook).unwrap();",
    ]);
    assert!(
        !copy_arguments(&nested).0.contains("ci_commit_gate.py"),
        "{nested}"
    );
    let multi = statement(&[
        "std::fs::copy(env!(\"CARGO_BIN_EXE_commit-msg\"), hook)",
        "/* a /* b */ ci_commit_gate.py",
        "*/ .unwrap();",
    ]);
    assert!(!copy_is_not_an_executable(path, &multi), "{multi}");
    let tail = statement(&["std::fs::copy(a, b); /* /* */ */ let x = 1;"]);
    assert_eq!(tail, "std::fs::copy(a, b);");
}

#[test]
fn the_record_copy_exemption_names_its_source_and_destination() {
    let path = "pg-spawnd/src/cli_review_tests.rs";
    let record = statement(&["std::fs::copy(record, mirror.join(\"record.json\")).unwrap();"]);
    assert!(copy_is_not_an_executable(path, &record));
    for line in [
        "std::fs::copy(env!(\"CARGO_BIN_EXE_tool\"), mirror.join(\"record.json\")).unwrap();",
        "std::fs::copy(record, tool_dir.join(\"record.json\")).unwrap();",
        "std::fs::copy(binary, mirror.join(\"record.json\")).unwrap();",
    ] {
        assert!(
            !copy_is_not_an_executable(path, &statement(&[line])),
            "{line}"
        );
    }
}

#[test]
fn the_install_fixture_copies_the_interpreted_gate_but_publishes_hooks_atomically() {
    let path = "pg-hook/tests/git_install.rs";
    let data = [
        r#"std::fs::copy(source.join("tools/ci_commit_gate.py"), root.join("tools/ci_commit_gate.py"));"#,
    ];
    let hook = [
        r#"std::fs::copy(source.join("tools/hooks/pre-push"), root.join("tools/hooks/pre-push"));"#,
    ];
    assert!(!unapproved_copy(path, &data));
    assert!(unapproved_copy(path, &hook));
}

#[test]
fn an_exempt_copy_does_not_cover_a_second_call_on_the_same_line() {
    let path = "pg-hook/tests/git_install.rs";
    let line = r#"fs::copy(source.join("tools/ci_commit_gate.py"), root.join("tools/ci_commit_gate.py"))?; fs::copy(env!("CARGO_BIN_EXE_tool"), &tool)?;"#;
    assert!(unapproved_copy(path, &[line]));
}
