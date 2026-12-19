use std::{fs, process::Command};

#[path = "../../test_support/python.rs"]
mod test_python;

/// Check and publish projections through the native command with no Python on PATH.
#[test]
fn genconfig_command_checks_and_writes_registry_projections() {
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("plangraph");
    fs::create_dir(&config).unwrap();
    let registry = config.join("hosts.json");
    fs::write(
        &registry,
        r#"{"hosts":[{"id":"local","transport":"local"},{"id":"a.b","transport":"ssh","os":"linux","repos":{"plangraph":{"root":"/srv/fixture"}}}]}"#,
    )
    .unwrap();

    let run = |operation| {
        Command::new(env!("CARGO_BIN_EXE_plangraph"))
            .env_clear()
            .env("XDG_CONFIG_HOME", root.path())
            .env("PATH", root.path())
            .args(["genconfig", operation])
            .output()
            .unwrap()
    };
    let rejected = run("check");
    assert_eq!(rejected.status.code(), Some(1));
    let diagnostic = String::from_utf8_lossy(&rejected.stderr);
    assert_eq!(diagnostic.lines().count(), 1);
    assert!(diagnostic.contains(r#"hosts[1].id: "a.b""#), "{diagnostic}");
    assert!(!config.join("ps-hosts.json").exists());

    fs::write(&registry, r#"{"hosts":[]}"#).unwrap();
    let drift = run("check");
    assert_eq!(drift.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&drift.stdout).contains("2 files differ"));
    assert!(!config.join("overflow-hosts.json").exists());
    assert!(run("write").status.success());
    let current = run("check");
    assert!(current.status.success(), "{current:?}");
    assert!(String::from_utf8_lossy(&current.stdout).contains("0 files differ"));
}

/// Keep projection diagnostics at the calling boundary and preserve configured paths on failure.
#[test]
fn genconfig_python_bridges_preserve_failures_and_remote_fallbacks() {
    let root = tempfile::tempdir().unwrap();
    let output = test_python::command()
        .args([
            "-c",
            r#"
import json
import subprocess
import sys
from pathlib import Path
from unittest.mock import patch
from plangraph.fleet_sync import genconfig
from plangraph import fleet_snapshot
from plangraph.spawner.remote_ps import registry_sources, _registry_entry

root, cli = Path(sys.argv[1]), sys.argv[2]
first = dict(id='worker', aliases=['build', 'BUILD', 'shared'], ssh_target='shared-target',
             os='linux', transport='ssh', repos={'plangraph': {'root': '/srv/worker'}},
             caps={'mem_floor_mb': 4096})
second = dict(id='guest', aliases=['shared'], ssh_target='shared-target',
              os='linux', transport='ssh', repos={'plangraph': {'root': '/srv/guest'}},
              wsl_distro='Fixture', caps={'mem_floor_mb': 4096})
(root / 'hosts.json').write_text(json.dumps({'hosts': [first, second]}))

with patch.object(fleet_snapshot, '_projection_binary', return_value=cli):
    rejected = subprocess.run([cli, 'genconfig', 'generate'], input='{"hosts": false}',
                              encoding='utf-8', capture_output=True, timeout=30)
    assert rejected.returncode == 1, rejected
    assert 'invalid registry field hosts' in rejected.stderr, rejected.stderr
    assert rejected.stdout == '', rejected.stdout
    try:
        genconfig.generate({'hosts': False})
    except ValueError:
        pass
    else:
        raise AssertionError('failed projection was accepted by the caller')
    names, targets = registry_sources(root)
    assert names['shared'] is None
    assert names['build']['src'] == '/srv/worker/src'
    assert len(targets['shared-target']) == 2
    assert _registry_entry({'target': 'shared-target', 'wsl_distro': 'Fixture'},
                           (names, targets))['src'] == '/srv/guest/src'
    with patch.object(genconfig, 'sources', side_effect=subprocess.TimeoutExpired('fixture', 30)):
        assert registry_sources(root) == ({}, {})
    with patch.object(genconfig, 'sources', return_value=[]):
        assert registry_sources(root) == ({}, {})
    with patch.object(subprocess, 'run', side_effect=AssertionError('called doctor runner')):
        assert registry_sources(root) == (names, targets)
    (root / 'hosts.json').write_text('{')
    assert registry_sources(root) == ({}, {})
with patch.object(fleet_snapshot, '_projection_binary', side_effect=RuntimeError('missing')):
    assert registry_sources(root) == ({}, {})
"#,
        ])
        .arg(root.path())
        .arg(env!("CARGO_BIN_EXE_plangraph"))
        .output()
        .unwrap();
    let diagnostic = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{diagnostic}");
    assert!(
        diagnostic.contains("invalid registry field hosts"),
        "{diagnostic}"
    );
}

/// A rejected native route projection only disables overflow admission.
#[test]
fn genconfig_rejection_disables_overflow() {
    let output = test_python::command()
        .args([
            "-c",
            r#"
import subprocess
import sys
from unittest.mock import patch
from plangraph import fleet_snapshot
from plangraph.spawner.overflow import placement_config

fallback = {'hosts': {}, 'public_repos': []}
with patch.object(fleet_snapshot, '_projection_binary', return_value=sys.argv[1]):
    assert placement_config({'hosts': False}) == fallback
for error in (subprocess.CalledProcessError(1, ['pg-spawnd'], output='{"overflow-hosts.json":{}}'),
              subprocess.TimeoutExpired(['pg-spawnd'], 30), RuntimeError('missing helper')):
    with patch.object(fleet_snapshot, '_projection_binary', side_effect=error):
        assert placement_config({'hosts': []}, 'check') == fallback
"#,
        ])
        .arg(env!("CARGO_BIN_EXE_plangraph"))
        .output()
        .unwrap();
    let diagnostic = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{diagnostic}");
    assert!(
        diagnostic.contains("invalid registry field hosts"),
        "{diagnostic}"
    );
}
