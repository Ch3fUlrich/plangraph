//! Command entry points used by the Python-to-Rust bridges.
use pg_worker_core::pytest_postgres;

/// Execute a named bridge with its expected arguments and output format.
pub(super) fn dispatch(args: &[String]) -> Option<i32> {
    let command = args.first()?.as_str();
    let rest = &args[1..];
    let result = match (command, rest) {
        ("affected-tree-hash", [root]) => {
            return Some(plangraph_cli::affected_test_run::print_tree_hash(
                root.as_ref(),
            ));
        }
        ("overflow-fallback-placement", [head, prefix]) => {
            return Some(overflow_fallback_placement(head, prefix));
        }
        ("overflow-fallback-placement", [head, prefix, registry]) => {
            if head.is_empty() || registry != "True" {
                println!("null");
                return Some(0);
            }
            return Some(overflow_fallback_placement(head, prefix));
        }
        ("overflow-placed-base", [head]) => return Some(overflow_placed_base(head)),
        ("postgres-keeper-source", []) => {
            pytest_postgres::read_postgres_support(std::io::stdin().lock())
                .map(|selects| selects.to_string())
                .map_err(|error| format!("{command}: {error}"))
        }
        ("postgres-test-source", [path]) => {
            pytest_postgres::read_source(path, std::io::stdin().lock())
                .map(|selects| selects.to_string())
                .map_err(|error| format!("{command}: {error}"))
        }
        ("postgres-tests", [head]) => std::env::current_dir()
            .map_err(|error| error.to_string())
            .and_then(|root| {
                pytest_postgres::inventory(&root, head).map_err(|error| error.to_string())
            })
            .map(|paths| serde_json::json!(paths).to_string()),
        ("review-cleanup-owner", [role, status, cancelled]) => {
            let owner = pg_worker_core::review_completion::cleanup_owner_can_finish(
                role,
                status,
                std::path::Path::new(cancelled),
            );
            Ok(owner.to_string())
        }
        ("review-effort-annotation", [role, decision]) => {
            let Some(decision) = pg_worker_core::review_run::effort_decision(role, decision) else {
                return Some(1);
            };
            Ok(decision.to_owned())
        }
        ("windows-ci-commands", []) => pg_worker_core::windows_ci_commands::run(),
        ("windows-watchdog-install", [flag]) if flag == "--help" => {
            println!(
                "plangraph windows-watchdog-install CHECKOUT PYTHON [DESTINATION enabled|disabled]"
            );
            return Some(0);
        }
        ("windows-watchdog-install", [root, python] | [root, python, _, _]) => {
            let result = match rest {
                [_, _, directory, mode] if matches!(mode.as_str(), "enabled" | "disabled") => {
                    install_watchdog(root, python, directory.as_ref(), mode == "disabled")
                }
                [_, _] => pg_worker_core::cleanup_policy::site_state().and_then(|state| {
                    install_watchdog(root, python, &state.join("watchdog/task"), false)
                }),
                _ => Err(std::io::Error::other("expected enabled or disabled")),
            };
            return Some(match result {
                Ok(()) => 0,
                Err(error) => {
                    eprintln!("{command}: {error}");
                    2
                }
            });
        }
        ("windows-watchdog-render", [root, python, destination]) => {
            return Some(match windows_watchdog_render(root, python, destination) {
                Ok(()) => 0,
                Err(error) => {
                    eprintln!("{command}: {error}");
                    2
                }
            });
        }
        _ => return None,
    };
    Some(match result {
        Ok(output) => {
            println!("{output}");
            0
        }
        Err(error) => {
            eprintln!("{error}");
            2
        }
    })
}

/// Write a Task Scheduler definition tied to the executable found at install time.
fn windows_watchdog_render(root: &str, python: &str, destination: &str) -> std::io::Result<()> {
    write_watchdog(
        root,
        python,
        &std::env::current_exe()?,
        destination.as_ref(),
    )
}

/// Resolve the task's Plangraph executable and run the platform registration command.
fn install_watchdog(
    root: &str,
    python: &str,
    directory: &std::path::Path,
    disabled: bool,
) -> std::io::Result<()> {
    let plangraph = watchdog_executable()?;
    register_watchdog(root, python, &plangraph, directory, disabled, |args| {
        let mut command = std::process::Command::new("schtasks");
        command.args(args);
        let output = pg_worker_core::host_command::capture(
            &mut command,
            std::time::Duration::from_secs(20),
        )?;
        if output.status.success() {
            Ok(())
        } else {
            Err(std::io::Error::other(format!(
                "schtasks returned {}\nstdout: {}\nstderr: {}",
                output.status,
                String::from_utf8_lossy(&output.stdout).trim(),
                String::from_utf8_lossy(&output.stderr).trim(),
            )))
        }
    })
}

/// Resolve a configured command via PATH, or pin the supplied filesystem path.
fn watchdog_executable() -> std::io::Result<std::path::PathBuf> {
    use std::{
        env, fs, io,
        path::{Component, Path},
    };
    let Some(value) = env::var_os("PLANGRAPH_BIN").filter(|value| !value.is_empty()) else {
        return env::current_exe();
    };
    let path = Path::new(&value);
    if matches!(
        path.components().collect::<Vec<_>>().as_slice(),
        [Component::Normal(_)]
    ) {
        let found = value
            .to_str()
            .and_then(|name| {
                pg_worker_core::env_check::find_cli(name, env::var_os("PATH").as_deref())
            })
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "PLANGRAPH_BIN command was not found on PATH",
                )
            })?;
        fs::canonicalize(found)
    } else {
        fs::canonicalize(path)
    }
}

/// Render the checkout's template and register it before applying the disabled option.
fn register_watchdog(
    root: &str,
    python: &str,
    plangraph: &std::path::Path,
    directory: &std::path::Path,
    disabled: bool,
    mut schedule: impl FnMut(&[&std::ffi::OsStr]) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let name = std::ffi::OsStr::new("Plangraph Stall Watchdog");
    let arg = std::ffi::OsStr::new;
    std::fs::create_dir_all(directory)?;
    let xml = directory.join("plangraph-stall-watchdog.xml");
    write_watchdog(root, python, plangraph, &xml)?;
    schedule(&[
        arg("/Create"),
        arg("/TN"),
        name,
        arg("/XML"),
        xml.as_os_str(),
        arg("/F"),
    ])?;
    if disabled {
        schedule(&[arg("/Change"), arg("/TN"), name, arg("/DISABLE")])?;
    }
    Ok(())
}

/// Encode the checkout template as Task Scheduler's UTF-16 XML.
fn write_watchdog(
    root: &str,
    python: &str,
    plangraph: &std::path::Path,
    destination: &std::path::Path,
) -> std::io::Result<()> {
    let template =
        std::fs::read_to_string(std::path::Path::new(root).join("deploy/watchdog/watchdog.xml"))?;
    let xml = render_watchdog(&template, root, python, &plangraph.to_string_lossy());
    let bytes: Vec<_> = std::iter::once(0xfeff)
        .chain(xml.encode_utf16())
        .flat_map(u16::to_le_bytes)
        .collect();
    std::fs::write(destination, bytes)
}

/// Substitute the three install-time paths as XML text in one pass.
fn render_watchdog(template: &str, root: &str, python: &str, plangraph: &str) -> String {
    let tokens = regex::Regex::new("@(?:ROOT|PYTHON|PLANGRAPH)@").expect("valid watchdog tokens");
    tokens
        .replace_all(template, |capture: &regex::Captures<'_>| {
            quick_xml::escape::escape(match &capture[0] {
                "@ROOT@" => root,
                "@PYTHON@" => python,
                _ => plangraph,
            })
            .into_owned()
        })
        .into_owned()
}

/// Return the transferred checkout ref, or the pinned commit if no ref was transferred.
fn overflow_placed_base(head: &str) -> i32 {
    match pg_worker_core::host_overflow::write_placed_base(
        head,
        std::io::stdin().lock(),
        std::io::stdout().lock(),
    ) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("overflow-placed-base: {error}");
            2
        }
    }
}

/// Make a worker ref for an explicit checkout whose commit needs no local bundle.
fn overflow_fallback_placement(head: &str, prefix: &str) -> i32 {
    if !matches!(head.len(), 40 | 64) || !head.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        eprintln!("overflow-fallback-placement: invalid checkout head");
        return 2;
    }
    let mut nonce = [0; 16];
    if let Err(error) = getrandom::fill(&mut nonce) {
        eprintln!("overflow-fallback-placement: {error}");
        return 2;
    }
    let reference = format!("{prefix}{:032x}", u128::from_ne_bytes(nonce));
    println!(
        "{}",
        serde_json::json!({"sha": head, "ref": reference, "staged": null})
    );
    0
}

#[cfg(test)]
mod tests {
    /// Installation writes escaped UTF-16 XML before registration and disables the requested task.
    #[test]
    fn windows_watchdog_installs_the_checkout_template_and_can_disable_the_task() {
        let tree = tempfile::tempdir().unwrap();
        let root = tree.path().join("space & root");
        let deploy = root.join("deploy/watchdog");
        std::fs::create_dir_all(&deploy).unwrap();
        std::fs::write(
            deploy.join("watchdog.xml"),
            include_str!("../../../deploy/watchdog/watchdog.xml"),
        )
        .unwrap();
        let destination = tree.path().join("tasks");
        let file = destination.join("plangraph-stall-watchdog.xml");
        let mut calls = Vec::new();
        super::register_watchdog(
            root.to_str().unwrap(),
            "C:/Program Files/A&B/python.exe",
            std::path::Path::new("C:/Tools/current-plangraph.exe"),
            &destination,
            true,
            |args| {
                assert!(file.is_file());
                calls.push(
                    args.iter()
                        .map(|arg| arg.to_os_string())
                        .collect::<Vec<_>>(),
                );
                Ok(())
            },
        )
        .unwrap();
        let bytes = std::fs::read(&file).unwrap();
        assert_eq!(&bytes[..2], &[0xff, 0xfe]);
        let wide = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_le_bytes)
            .collect::<Vec<_>>();
        let xml = String::from_utf16(&wide).unwrap();
        let mut reader = quick_xml::Reader::from_str(&xml);
        let mut depth = 0usize;
        loop {
            match reader.read_event().expect("well-formed Task Scheduler XML") {
                quick_xml::events::Event::Start(element) => {
                    if depth == 0 {
                        assert_eq!(element.name().as_ref(), b"Task");
                    }
                    depth += 1;
                }
                quick_xml::events::Event::End(_) => depth -= 1,
                quick_xml::events::Event::Eof => break,
                _ => {}
            }
        }
        assert_eq!(depth, 0, "all task elements are closed");
        assert!(xml.contains(r#"encoding="UTF-16""#));
        assert!(xml.contains("<Command>C:/Program Files/A&amp;B/python.exe</Command>"));
        assert!(xml.contains("<Arguments>-m plangraph.spawner.stall_watchdog tick</Arguments>"));
        assert!(xml.contains(r"space &amp; root\src</WorkingDirectory>"));
        assert!(xml.contains("<Command>C:/Tools/current-plangraph.exe</Command>"));
        assert_eq!(calls.len(), 2);
        assert_eq!(
            calls[0],
            [
                "/Create".into(),
                "/TN".into(),
                "Plangraph Stall Watchdog".into(),
                "/XML".into(),
                file.into_os_string(),
                "/F".into()
            ]
        );
        assert_eq!(
            calls[1],
            ["/Change", "/TN", "Plangraph Stall Watchdog", "/DISABLE"]
        );
    }

    /// Both watchdog actions bind a command and a working directory at install time.
    #[test]
    fn windows_watchdog_actions_have_install_time_paths_and_a_two_minute_budget() {
        let template = include_str!("../../../deploy/watchdog/watchdog.xml");
        let rendered = super::render_watchdog(
            template,
            r"C:\repo & fixtures",
            r"C:\Python\python.exe",
            r"C:\installed tools\plangraph.exe",
        );
        assert!(rendered.contains("<ExecutionTimeLimit>PT2M</ExecutionTimeLimit>"));
        assert!(rendered.contains("<Interval>PT2M</Interval>"));
        assert!(rendered.contains(r"<Command>C:\Python\python.exe</Command>"));
        assert!(rendered.contains(concat!(
            r"<Exec><Command>C:\installed tools\plangraph.exe</Command>",
            "<Arguments>orphan-keepalives --apply</Arguments>",
            r"<WorkingDirectory>C:\repo &amp; fixtures</WorkingDirectory></Exec>"
        )));
        assert!(!rendered.contains("%USERPROFILE%"));
        assert!(!rendered.contains('@'));
    }
}
