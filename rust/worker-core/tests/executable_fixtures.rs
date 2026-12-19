//! Keep executable fixture writes on the shared atomic publication path.

#[path = "executable_fixtures/copies.rs"]
mod copies;

/// Git starts the copied commit hook itself, so its fixture must complete the exec probe.
#[test]
fn git_commit_message_fixture_probes_the_hook_before_git_execs_it() {
    let source = include_str!("../../pg-hook/tests/commit_message.rs");
    let hook = source
        .split_once("hooks.join(\"commit-msg\")")
        .expect("commit-msg fixture destination")
        .0;
    assert!(
        hook.trim_end()
            .ends_with("executable_test_support::write_ready_executable("),
        "the fixture must probe the executable before Git can run it"
    );
}

#[test]
fn executable_fixtures_use_the_shared_writer() {
    // Cargo runs integration tests in their crate directory. A shared build can
    // reuse a binary compiled in a different checkout.
    let crate_dir = std::env::current_dir().unwrap();
    let rust = crate_dir.parent().unwrap();
    let mut directories = vec![rust.to_path_buf()];
    let mut offenders = Vec::new();
    while let Some(directory) = directories.pop() {
        for entry in std::fs::read_dir(directory).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                if entry.file_name() != "target" {
                    directories.push(path);
                }
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                let name = path
                    .strip_prefix(rust)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                if matches!(
                    name.as_str(),
                    "worker-core/tests/executable_fixtures.rs"
                        | "worker-core/tests/executable_fixtures/copies.rs"
                ) {
                    continue;
                }
                let source = std::fs::read_to_string(&path).unwrap();
                let lines: Vec<&str> = source.lines().collect();
                for (number, line) in lines.iter().enumerate() {
                    if line.trim_start().starts_with("//") {
                        continue;
                    }
                    let literal =
                        writes_executable_mode(line) && !mode_is_not_a_fixture_write(&name, line);
                    let computed =
                        sets_computed_mode(line) && !computed_mode_is_not_a_fixture(&name, line);
                    let copied = copies::unapproved_copy(&name, &lines[number..]);
                    if literal || computed || copied {
                        offenders.push(format!("{name}:{}", number + 1));
                    }
                }
            }
        }
    }
    offenders.sort();
    assert!(
        offenders.is_empty(),
        "use executable_test_support for {}",
        offenders.join(", ")
    );
}

fn mode_is_not_a_fixture_write(path: &str, line: &str) -> bool {
    match path {
        // Production file writers and directory permissions.
        "plangraph-cli/src/atomic.rs" => {
            line.trim() == "file.set_permissions(fs::Permissions::from_mode(0o755))"
        }
        "plangraph-cli/src/host_sync_release.rs" => {
            line.trim() == ".set_permissions(fs::Permissions::from_mode(0o755))?;"
        }
        "pg-spawnd/src/session/storage.rs" => line.trim() == ".mode(0o700)",
        // The oversight inbox creates private directories, not executables.
        "plangraph-cli/src/oversight/inbox.rs" => line.trim() == "builder.mode(0o700);",
        // OpenHands repairs directory permissions and exercises that repair on an exposed directory.
        "pg-spawnd/src/openhands_profiles.rs" => {
            line.trim() == "fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;"
        }
        "pg-spawnd/tests/openhands_profiles.rs" => {
            line.trim() == "fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();"
        }
        // A private scratch directory for the repository check binary, not a file the test executes.
        "plangraph-cli/src/fast_check_gate.rs" => {
            line.trim() == ".permissions(fs::Permissions::from_mode(0o700))"
        }
        // Directory modes: the evidence directory and the record tree the guard under test reads.
        "plangraph-cli/tests/fast_check_slot_reuse.rs" => {
            line.trim() == "fs::DirBuilder::new().mode(0o700).create(&evidence).unwrap();"
        }
        "plangraph-cli/tests/land_train_merge_body.rs" => {
            line.trim() == "fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();"
        }
        // Python inside a Rust string: a stand-in for an old installed binary that the code under
        // test only finds on PATH (its subprocess calls are patched out).
        "pg-spawnd/tests/named_host_overflow.rs" => line.trim() == "installed.chmod(0o700)",
        "plangraph-cli/src/keeper_outbox/mod.rs" | "worker-core/src/writer_blob.rs" => {
            line.trim() == "builder.mode(0o700);"
        }
        "worker-core/src/run/record_io.rs" => matches!(
            line.trim(),
            "builder.mode(0o700);" | "directory.permissions(fs::Permissions::from_mode(0o700));"
        ),
        // This test keeps the write descriptor open to trigger the busy-exec retry.
        "worker-core/src/stall.rs" => line.contains("set_permissions(&p,"),
        // These tests exercise mode metadata or directory access.
        "worker-core/src/sandbox_env.rs" => {
            line.contains("set_permissions(&dir,")
                || line.contains("set_permissions(&target,")
                || line.contains("set_permissions(path,")
                || line.trim() == "b.mode(0o700);"
        }
        "worker-core/src/finalize_promote_tests.rs" => line.contains("set_permissions(&dir,"),
        "worker-core/src/private_targets_tests.rs" => {
            line.contains("set_permissions(&public,")
                || line.contains("DirBuilder::new().mode(0o700).create(")
        }
        "worker-core/src/slots/liveness/tests.rs" => line.contains("set_permissions(&parent,"),
        "worker-core/src/slots/liveness/tests/lock_tests.rs" => {
            line.contains("set_permissions(&fd_dir,") || line.contains("set_permissions(&parent,")
        }
        "worker-core/src/unit_refs/tests.rs" => line.contains("set_permissions(&trees,"),
        "worker-core/src/writer_salvage_snapshot_tests.rs" => {
            line.contains("set_permissions(root.join(name),")
        }
        "pg-spawnd/src/bin/ci-temporal.rs" => line.contains("builder.permissions("),
        "pg-spawnd/src/cli_review_tests.rs" | "plangraph-cli/src/land/build_delta_tests.rs" => {
            line.contains("set_permissions(path,")
        }
        "pg-spawnd/tests/common/mod.rs" => {
            line.contains(".permissions(std::fs::Permissions::from_mode(")
                || line.contains("set_permissions(dir.path(),")
                || line.contains("DirBuilder::new().mode(0o700).create(")
        }
        "pg-spawnd/src/transport_unix.rs" => {
            line.contains(".permissions(std::fs::Permissions::from_mode(")
                || line.trim() == ".mode(0o700)"
                || line.contains("DirBuilder::new().mode(0o700).create(")
                || line.contains("set_permissions(base,")
                || line.contains("set_permissions(&dir,")
                || line.contains(
                    "set_permissions(temp.path(), std::fs::Permissions::from_mode(0o755))",
                )
        }
        "pg-spawnd/tests/native_evidence.rs" => line.contains("directory.chmod("),
        "worker-core/src/fleet_foundation_tick_state_tests.rs" => {
            line.contains(r#"set_permissions(".","#)
        }
        // Disk-hygiene fixtures exercise private, exposed, or read-only directories.
        "worker-core/src/bin/pg_disk_hygiene/scratch_tests.rs" => {
            line.trim() == "fs::DirBuilder::new().mode(0o700).create(target).unwrap();"
        }
        "worker-core/src/bin/pg_disk_hygiene/tests.rs" => {
            line.trim() == "let read_only = fs::Permissions::from_mode(0o555);"
        }
        "worker-core/src/disk_runtime_fallback_tests.rs" => [
            "&idle",
            "proc.join(\"200/fd\")",
            "proc.join(\"300/fd\")",
            "&exposed",
            "&private",
        ]
        .iter()
        .any(|dir| {
            line.trim_start()
                .starts_with(&format!("fs::set_permissions({dir},"))
        }),
        "worker-core/src/idle_targets_tests.rs" => line.contains("set_permissions(&hidden,"),
        _ => false,
    }
}

/// Directory mode exceptions must leave adjacent executable file writes covered.
#[test]
fn openhands_directory_modes_keep_file_modes_covered() {
    for (path, directory, file) in [
        (
            "pg-spawnd/src/openhands_profiles.rs",
            "fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;",
            "fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;",
        ),
        (
            "pg-spawnd/tests/openhands_profiles.rs",
            "fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();",
            "fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();",
        ),
        (
            "worker-core/src/run/record_io.rs",
            "directory.permissions(fs::Permissions::from_mode(0o700));",
            "file.set_permissions(fs::Permissions::from_mode(0o700))?;",
        ),
    ] {
        assert!(writes_executable_mode(directory) && mode_is_not_a_fixture_write(path, directory));
        assert!(writes_executable_mode(file));
        assert!(!mode_is_not_a_fixture_write(path, file));
    }
}

/// What a mode setter is given: a literal that is the whole argument, or anything else.
enum Argument {
    Literal(u32),
    Computed,
}

/// Every mode setter on the line with its argument. A literal counts only when it is the entire
/// argument, so `0o600 | 0o100` and an argument that continues on the next line are computed.
fn mode_arguments(line: &str) -> Vec<Argument> {
    let mut found = Vec::new();
    for setter in ["::from_mode", ".set_mode", ".chmod", ".mode"] {
        for (offset, _) in line.match_indices(setter) {
            let Some(argument) = line[offset + setter.len()..]
                .trim_start()
                .strip_prefix('(')
                .map(str::trim_start)
            else {
                continue;
            };
            if argument.starts_with(')') {
                continue; // an accessor such as `.mode()`
            }
            found.push(match literal_argument(argument) {
                Some((mode, rest))
                    if matches!(rest.trim_start().chars().next(), Some(')' | ',')) =>
                {
                    Argument::Literal(mode)
                }
                _ => Argument::Computed,
            });
        }
    }
    found
}

/// The numeric literal that starts `text` and what follows it (an integer suffix is skipped).
fn literal_argument(text: &str) -> Option<(u32, &str)> {
    let (radix, digits) = if let Some(digits) = text.strip_prefix("0o") {
        (8, digits)
    } else if let Some(digits) = text.strip_prefix("0x") {
        (16, digits)
    } else if let Some(digits) = text.strip_prefix("0b") {
        (2, digits)
    } else if text.starts_with(|c: char| c.is_ascii_digit()) {
        (10, text)
    } else {
        return None;
    };
    let end = digits
        .find(|ch: char| !ch.is_digit(radix) && ch != '_')
        .unwrap_or(digits.len());
    let mode = u32::from_str_radix(&digits[..end].replace('_', ""), radix).ok()?;
    let rest = &digits[end..];
    let rest = match rest.strip_prefix(['u', 'i']) {
        Some(width) => width.trim_start_matches(|c: char| c.is_ascii_digit()),
        None => rest,
    };
    Some((mode, rest))
}

/// A mode setter whose argument is not a plain literal: the guard cannot read its bits, so each such
/// call needs a justified exemption below.
fn sets_computed_mode(line: &str) -> bool {
    mode_arguments(line)
        .iter()
        .any(|argument| matches!(argument, Argument::Computed))
}

fn computed_mode_is_not_a_fixture(path: &str, line: &str) -> bool {
    match path {
        // The shared writer publishes with the mode its caller names.
        "worker-core/src/executable_test_support.rs" => {
            line.trim() == "file.set_permissions(std::fs::Permissions::from_mode(mode))"
        }
        // Production writer of a remote step's declared file mode.
        "worker-core/src/remote_steps.rs" => matches!(
            line.trim(),
            ".mode(spec.mode)" | "file.set_permissions(fs::Permissions::from_mode(spec.mode))"
        ),
        // Reclaim gives directory owners write and search access before walking the tree.
        "worker-core/src/cargo_pool_trim.rs" => {
            line.trim() == "fs::set_permissions(dir, fs::Permissions::from_mode(mode | 0o700))?;"
        }
        // These tests walk non-executable subjects (a credential file, a socket directory) through modes
        // to see them refused.
        "og-memory/src/credentials.rs" => line.trim()
            == "std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();",
        "pg-spawnd/src/transport_unix.rs" => {
            line.contains("set_permissions(&dir, std::fs::Permissions::from_mode(mode))")
        }
        "pg-spawnd/tests/serve_cli.rs" => {
            line.contains("set_permissions(tmp.path(), std::fs::Permissions::from_mode(mode))")
        }
        // Python inside a Rust string: it takes a directory away from its owner and gives it back.
        "plangraph-cli/tests/ci_workflow_rules/python_inputs.rs" => matches!(
            line.trim(),
            "os.chmod(base / 'locked', 0)" | "os.chmod(base / 'locked', 0o700)"
        ),
        _ => false,
    }
}

fn writes_executable_mode(line: &str) -> bool {
    mode_arguments(line)
        .iter()
        .any(|argument| matches!(argument, Argument::Literal(mode) if mode & 0o111 != 0))
}

#[test]
fn recognizes_mode_setters_with_any_execute_bit() {
    for setter in [
        "OpenOptions::new().mode(0o711)",
        "Permissions::from_mode(0o100)",
        "permissions.set_mode(0o010)",
        "path.chmod(0o001)",
        "OpenOptions::new().mode(0x1ff)",
    ] {
        assert!(writes_executable_mode(setter), "{setter}");
    }
    for other in [
        "OpenOptions::new().mode(0o644)",
        "metadata.permissions().mode() & 0o111",
        "Permissions::from_mode(0o600)",
    ] {
        assert!(!writes_executable_mode(other), "{other}");
    }
}

#[test]
fn recognizes_computed_mode_setters() {
    for setter in [
        "std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();",
        "file.set_permissions(Permissions::from_mode(MODE))",
        "permissions.set_mode(current | extra)",
        "OpenOptions::new().mode(spec.mode)",
        "path.chmod(bits)",
    ] {
        assert!(sets_computed_mode(setter), "{setter}");
    }
    for other in [
        "OpenOptions::new().mode(0o644)",
        "metadata.permissions().mode() & 0o111",
        "Permissions::from_mode(0o600)",
        "let mode = configured_mode(role);",
    ] {
        assert!(!sets_computed_mode(other), "{other}");
    }
}

#[test]
fn a_literal_inside_an_expression_is_a_computed_mode() {
    for setter in [
        "OpenOptions::new().mode(0o600 | 0o100)",
        "Permissions::from_mode(0o644 | 0o111)",
        "permissions.set_mode(0o600 + 0o100)",
        "OpenOptions::new().mode(",
    ] {
        assert!(sets_computed_mode(setter), "{setter}");
        assert!(!writes_executable_mode(setter), "{setter}");
    }
    assert!(writes_executable_mode("Permissions::from_mode(0o755u32)"));
    assert!(writes_executable_mode("Permissions::from_mode(0o755_u32)"));
    assert!(!sets_computed_mode("Permissions::from_mode(0o755)"));
}

#[test]
fn rejects_an_unapproved_computed_fixture_mode() {
    let line = "file.set_permissions(Permissions::from_mode(executable_mode))";
    assert!(sets_computed_mode(line) && !computed_mode_is_not_a_fixture("demo/tests/cli.rs", line));
}

/// Only the scanner's directory lock and restore belong to its mode exemption.
#[test]
fn moved_python_input_scanner_exempts_only_its_directory_modes() {
    let scanner = "plangraph-cli/tests/ci_workflow_rules/python_inputs.rs";
    for line in [
        "os.chmod(base / 'locked', 0)",
        "os.chmod(base / 'locked', 0o700)",
    ] {
        assert!(sets_computed_mode(line), "{line}");
        assert!(computed_mode_is_not_a_fixture(scanner, line), "{line}");
        assert!(!computed_mode_is_not_a_fixture("demo/tests/cli.rs", line));
    }
    assert!(!computed_mode_is_not_a_fixture(
        scanner,
        "os.chmod(base / 'locked', supplied_mode)"
    ));
}
