use super::*;

/// Environment-selected pip write targets must pass the same drive guard as explicit targets.
#[test]
fn pip_environment_targets_are_guarded() {
    let args = ["pip", "install", "fixture"].map(OsString::from);
    for target in ["/mnt/c/fixture-venv", "/mnt/c/fixture-venv/bin/python"] {
        assert_eq!(
            guard_args_with_project(
                Path::new("/tmp"),
                None,
                &args,
                None,
                None,
                &[Path::new(target)]
            ),
            Err(ENV_REFUSAL)
        );
    }
}
use std::fs;

/// A bare interpreter selector can be used with a Linux environment on WSL.
#[test]
fn follow_up_uv_allows_bare_python_selectors() {
    let cache = tempfile::tempdir().unwrap();
    let cwd = Path::new("/mnt/d/uv-guard-fixture");
    let target = cache.path().join("environment");
    for args in [
        &["pip", "install", "example", "--python", "3.12"][..],
        &["pip", "install", "example", "-pcpython-3.12"],
    ] {
        let args = args.iter().map(OsString::from).collect::<Vec<_>>();
        assert!(
            guard_args_with_project(cwd, Some(&target), &args, None, None, &[]).is_ok(),
            "{args:?}"
        );
    }
    let args = ["pip", "install", "example", "--python", "./bin/python"].map(OsString::from);
    assert_eq!(
        guard_args_with_project(cwd, Some(&target), &args, None, None, &[]),
        Err(ENV_REFUSAL)
    );
}

/// An unresolved parent traversal cannot hide a future environment on a drive mount.
#[test]
fn follow_up_uv_refuses_unresolved_parent_targets() {
    let args = ["venv", "../../mnt/d/uv-guard-fixture/.venv"].map(OsString::from);
    assert_eq!(
        guard_args_with_project(
            Path::new("/tmp/uv-guard-fixture"),
            None,
            &args,
            None,
            None,
            &[]
        ),
        Err(ENV_REFUSAL)
    );
    let tree = tempfile::tempdir().unwrap();
    let cwd = tree.path().join("checkout");
    fs::create_dir(&cwd).unwrap();
    assert!(guard_target(&cwd, Path::new("../new-environment")).is_ok());
}

/// Option arguments before the command cannot hide an explicit pip destination.
#[test]
fn follow_up_uv_consumes_options_before_the_command() {
    for prefix in [
        &["--log-level", "debug", "pip"][..],
        &["--python-preference", "only-system", "pip"],
        &["--refresh-package", "fixture", "pip"],
        &["pip", "--cert", "fixture.pem"],
        &["pip", "--cert=fixture.pem"],
    ] {
        let args: Vec<_> = prefix
            .iter()
            .copied()
            .chain([
                "install",
                "--target=/mnt/d/uv-guard-fixture/.venv",
                "example",
            ])
            .map(OsString::from)
            .collect();
        assert_eq!(
            guard_args_with_project(Path::new("/tmp"), None, &args, None, None, &[]),
            Err(ENV_REFUSAL),
            "{args:?}"
        );
    }
}

/// A mounted Windows checkout gets a Linux cache path.
#[test]
fn uv_wsl_launcher_isolates_the_project_environment() {
    let cache = tempfile::tempdir().unwrap();
    let digest = Sha256::digest(b"/mnt/d/example");
    let expected = cache
        .path()
        .join(".cache/uv-envs")
        .join(format!("{digest:x}"));
    assert_eq!(
        project_environment(Path::new("/mnt/d/example"), cache.path()).unwrap(),
        Some(expected)
    );
}

/// A Windows venv must identify the Windows interpreter that created it.
#[test]
fn uv_wsl_guard_refuses_a_non_windows_home() {
    let checkout = tempfile::tempdir().unwrap();
    let venv = checkout.path().join(".venv");
    fs::create_dir(&venv).unwrap();
    let config = venv.join("pyvenv.cfg");
    fs::write(&config, "home = /usr/bin\r\n").unwrap();
    assert_eq!(
        check_windows_checkout(checkout.path(), Some(Path::new("/var/cache/uv-env"))),
        Err("uv_windows_venv_home")
    );
    fs::write(config, "home = C:\\Python\r\n").unwrap();
    assert!(check_windows_checkout(checkout.path(), Some(Path::new("/var/cache/uv-env"))).is_ok());
}

/// An absent override or one directed to a Windows mount could create a Windows venv.
#[test]
fn uv_wsl_guard_refuses_a_checkout_local_environment() {
    let checkout = tempfile::tempdir().unwrap();
    for target in [
        None,
        Some(Path::new(".venv")),
        Some(Path::new("/mnt/d/project/.venv")),
    ] {
        assert_eq!(
            check_windows_checkout(checkout.path(), target),
            Err("uv_windows_project_environment")
        );
    }
}

/// Linux checkouts keep their existing uv settings.
#[test]
fn uv_wsl_does_not_change_linux_checkout_behavior() {
    let checkout = tempfile::tempdir().unwrap();
    assert_eq!(
        project_environment(checkout.path(), checkout.path()).unwrap(),
        None
    );
    assert!(guard(checkout.path(), None).is_ok());
}

/// UV_PROJECT has the same protection as an explicit project argument.
#[test]
fn round_two_checks_a_project_selected_through_the_environment() {
    let path = std::path::Path::new("/mnt/c/fixture-project");
    let args = vec!["sync".into()];
    assert_eq!(
        guard_args_with_project(
            std::path::Path::new("/tmp"),
            None,
            &args,
            None,
            Some(path),
            &[]
        ),
        Err("uv_windows_project_environment")
    );
}

/// Explicit output and interpreter paths cannot direct uv to a Windows environment.
#[test]
fn alpha_regression_uv_guards_explicit_windows_targets() {
    for args in [
        &["-C", "/mnt/d/demo", "sync"][..],
        &["-C/mnt/d/demo", "sync"],
        &["venv", "/mnt/d/demo/.venv"],
        &["venv", "--activators", "bash", "/mnt/d/demo/.venv"],
        &["venv", "--", "/mnt/d/demo/.venv"],
        &["pip", "install", "example", "--target=/mnt/d/demo/.venv"],
        &[
            "pip",
            "install",
            "example",
            "--python",
            "/mnt/d/demo/.venv/Scripts/python.exe",
        ],
    ] {
        let args = args.iter().map(OsString::from).collect::<Vec<_>>();
        assert_eq!(
            guard_args_with_project(Path::new("/tmp"), None, &args, None, None, &[]),
            Err(ENV_REFUSAL),
            "{args:?}"
        );
    }
}

/// Drive roots are protected and repeated checkout names get independent environments.
#[test]
fn alpha_regression_uv_uses_the_full_checkout_identity() {
    let home = tempfile::tempdir().unwrap();
    assert!(windows_mount(Path::new("/mnt/d")));
    assert_eq!(guard(Path::new("/mnt/d"), None), Err(ENV_REFUSAL));
    let target = |path| {
        project_environment(Path::new(path), home.path())
            .unwrap()
            .unwrap()
    };
    assert_ne!(target("/mnt/d/demo"), target("/mnt/e/demo"));
    assert_ne!(target("/mnt/d/demo"), target("/mnt/d/sub/demo"));
}
