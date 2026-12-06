use std::{fs, process::Command};

fn check(source: &str) -> std::process::Output {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("tests")).unwrap();
    fs::write(dir.path().join("tests/case.rs"), source).unwrap();
    Command::new(env!("CARGO_BIN_EXE_pg-policy"))
        .arg("--test-sources")
        .arg(dir.path())
        .output()
        .unwrap()
}

#[test]
fn rejects_raw_lf_split_and_host_home_with_locations() {
    let home = ["/home", "/fixture-user/data"].concat();
    let output = check(&format!(
        "fn test() {{\nlet text = std::fs::read_to_string(\"input\").unwrap();\nlet jobs = text.split_once(\"\\njobs:\\n\");\nlet home = \"{home}\";\n}}"
    ));
    assert!(!output.status.success());
    let diagnostics = String::from_utf8(output.stdout).unwrap();
    assert!(
        diagnostics.contains("tests/case.rs:3: CRLF"),
        "{diagnostics}"
    );
    assert!(
        diagnostics.contains("tests/case.rs:4: host home"),
        "{diagnostics}"
    );
}

#[test]
fn accepts_normalized_reads_and_unrelated_splits() {
    let output = check(
        r#"fn test() {
        let text = std::fs::read_to_string("input").unwrap().replace("\r\n", "\n");
        let jobs = text.split_once("\njobs:\n");
        let literal = "a\nb";
        let parts = literal.split('\n');
    }"#,
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
}

#[test]
fn rejects_alias_inline_and_discarded_normalization() {
    for source in [
        r#"fn test() { let s = std::fs::read_to_string("x").unwrap(); let alias = s; alias.split('\n'); }"#,
        r#"fn test() { std::fs::read_to_string("x").unwrap().split_once("\njob"); }"#,
        r#"fn test() { let s = std::fs::read_to_string("x").unwrap(); s.replace("\r\n", "\n"); s.split('\n'); }"#,
        r#"fn test() { let s = std::fs::read_to_string("x").unwrap(); let other = "".replace("\r\n", "\n"); s.split('\n'); }"#,
        r#"fn test() { let s = std::fs::read_to_string("x").unwrap(); s.split('\n').next().unwrap().replace("\r\n", "\n"); }"#,
        r#"fn test() { let s = std::fs::read_to_string("x").unwrap(); { let s = "safe"; } s.split('\n'); }"#,
    ] {
        let output = check(source);
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("CRLF"),
            "{source}"
        );
    }
}

#[test]
fn accepts_reassigned_normalization_and_crlf_source() {
    let source = r#"fn test() {
        let mut s = std::fs::read_to_string("x").unwrap();
        s = s.replace("\r\n", "\n");
        s.split('\n');
    }"#;
    let output = check(&source.replace('\n', "\r\n"));
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
}

#[test]
fn repository_test_sources_are_portable() {
    let output = Command::new(env!("CARGO_BIN_EXE_pg-policy"))
        .arg("--test-sources")
        .arg(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
}

/// The test marker decorator, assembled so the source holds no address-shaped literal.
const MARKED: &str = concat!("@", "pytest.mark.real_build_probe");

fn check_python(source: &str) -> (bool, String) {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("tests")).unwrap();
    fs::write(dir.path().join("tests/test_case.py"), source).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_pg-policy"))
        .arg("--test-sources")
        .arg(dir.path())
        .output()
        .unwrap();
    (
        output.status.success(),
        String::from_utf8(output.stdout).unwrap(),
    )
}

fn assert_refused(source: &str, line: usize, test: &str) {
    let (ok, stdout) = check_python(source);
    assert!(!ok, "{source}");
    let expected = format!("tests/test_case.py:{line}: {test} asserts a build-target probe value");
    assert!(
        stdout.lines().any(|l| l.starts_with(&expected)),
        "{expected}\n{stdout}"
    );
}

fn assert_accepted(source: &str) {
    let (ok, stdout) = check_python(source);
    assert!(
        ok && !stdout.contains("build-target probe"),
        "{source}\n{stdout}"
    );
}

#[test]
fn build_probe_policy_flags_fixture_to_fixture_comparison() {
    assert_refused(
        "from plangraph.spawner import host_ready as h\n\n\
         def test_two(tmp_path):\n    \
             target = h.shared_cargo_target()\n    \
             assert h.cargo_child_env({})['CARGO_TARGET_DIR'] == str(target)\n",
        5,
        "test_two",
    );
    // An import alias and a cast still carry the probe's answer.
    assert_refused(
        "from plangraph.spawner.host_ready_source import build_target as placement\n\n\
         def test_alias():\n    \
             primary = placement()['primary']\n    \
             assert Path(primary) == Path(placement()['primary'])\n",
        5,
        "test_alias",
    );
}

#[test]
fn build_probe_policy_flags_probe_operand_in_called_helper() {
    let source = "import os\nfrom plangraph.spawner import host_ready\n\n\
        def exercise(tmp_path):\n    \
            assert os.environ.get('CARGO_TARGET_DIR') == str(host_ready.shared_cargo_target())\n\n\
        def test_first(tmp_path):\n    exercise(tmp_path)\n\n\
        def test_second(tmp_path):\n    exercise(tmp_path)\n";
    let (ok, stdout) = check_python(source);
    assert!(!ok);
    let rows: Vec<&str> = stdout
        .lines()
        .filter(|l| l.contains("build-target probe"))
        .collect();
    // One diagnostic for the helper's assertion line, naming every test that reaches it.
    assert_eq!(rows.len(), 1, "{stdout}");
    assert!(
        rows[0].starts_with("tests/test_case.py:5: test_first, test_second asserts"),
        "{stdout}"
    );
}

#[test]
fn build_probe_policy_requires_marker_or_recorded_argv() {
    let probe = "from plangraph.spawner import host_ready as h\n";
    let body =
        "    assert h.cargo_child_env({})['CARGO_TARGET_DIR'] == str(h.shared_cargo_target())\n";
    // A counter or an unrelated command assertion does not show the probe ran.
    for extra in [
        "    assert len(build_probe_argv) == 1\n",
        "    assert build_probe_argv[-1][1:3] == ('pin', 'show')\n",
        "    assert ['x', 'host', 'build-target'][1:3] == ['host', 'build-target']\n",
        "    assert build_probe_argv and ('host', 'build-target')[1:3] == ('build-target',)\n",
    ] {
        let source = format!("{probe}\ndef test_weak(build_probe_argv):\n{body}{extra}");
        assert_refused(&source, 4, "test_weak");
    }
    // Test, class and module markers each accept.
    assert_accepted(&format!("{probe}\n{MARKED}\ndef test_marked():\n{body}"));
    assert_accepted(&format!(
        "{probe}\n{MARKED}\nclass TestReal:\n    def test_method(self):\n    {body}"
    ));
    assert_accepted(&format!(
        "{probe}\npytestmark = [pytest.mark.real_build_probe]\n\ndef test_module():\n{body}"
    ));
    // The recorded command, in the test or through a helper's capture parameter, accepts.
    assert_accepted(&format!(
        "{probe}\ndef test_recorded(build_probe_argv):\n{body}    assert build_probe_argv[-1][1:3] == ('host', 'build-target')\n"
    ));
    assert_accepted(&format!(
        "{probe}\ndef check(tmp_path, *, argv):\n{body}    assert [a[1:3] for a in argv] == [('host', 'build-target')]\n\n\
         def test_helper(tmp_path, build_probe_argv):\n    check(tmp_path, argv=build_probe_argv)\n"
    ));
    // A helper that receives no capture does not borrow the test's fixture name.
    assert_refused(
        &format!(
            "{probe}\ndef check(argv):\n{body}    assert argv[-1][1:3] == ('host', 'build-target')\n\n\
             def test_unbound(build_probe_argv):\n    check([])\n"
        ),
        4,
        "test_unbound",
    );
    // Setup-only probe use asserts nothing about the probe.
    assert_accepted(&format!(
        "{probe}\ndef test_setup(tmp_path):\n    target = h.shared_cargo_target()\n    target.mkdir()\n    assert tmp_path.exists()\n"
    ));
}
