#![cfg(unix)]

#[cfg(test)]
#[path = "../../test_support/python.rs"]
mod test_python;

use std::{fs, path::Path};

#[test]
fn sccache_environment_uses_one_host_cache_and_falls_back_when_missing() {
    let home = tempfile::tempdir().unwrap();
    let tools = home.path().join("bin");
    fs::create_dir(&tools).unwrap();
    let cache = tools.join("sccache");
    pg_worker_core::executable_test_support::write_executable(&cache, "fixture");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_plangraph"), tools.join("plangraph")).unwrap();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../src");
    let output = test_python::command()
        .env("PYTHONPATH", source)
        .env("HOME", home.path())
        .env_remove("RUSTC_WRAPPER")
        .env_remove("CI")
        .env_remove("CARGO_INCREMENTAL")
        .env_remove("CARGO_BUILD_JOBS")
        .env_remove("PLANGRAPH_RUST_BUILD_INCREMENTAL")
        .env_remove("PLANGRAPH_RUST_BUILD_MIN_JOBS")
        .env_remove("PLANGRAPH_RUST_BUILD_DEBUG_INFO")
        .env_remove("SCCACHE_DIR")
        .env_remove("PLANGRAPH_SCCACHE")
        .env_remove("PLANGRAPH_SCCACHE_CACHE_SIZE")
        .env_remove("SCCACHE_CACHE_SIZE")
        .arg("-c")
        .arg(
            r#"
import os, sys
from pathlib import Path
from unittest.mock import patch
from plangraph.spawner.host_ready import cargo_child_env, main

home = Path.home()
base = dict(PATH=sys.argv[1], HOME=str(home))
wrapped = cargo_child_env(base)
assert wrapped['RUSTC_WRAPPER'] == str(home/'bin/sccache')
assert wrapped['SCCACHE_DIR'] == str(home/'.cache/plangraph/sccache')
assert wrapped['SCCACHE_CACHE_SIZE'] == '20G'
assert wrapped['CARGO_INCREMENTAL'] == '1'
assert wrapped['CARGO_BUILD_JOBS'].isdigit() and int(wrapped['CARGO_BUILD_JOBS']) >= 1
assert cargo_child_env(dict(base, CI='true'))['CARGO_INCREMENTAL'] == '0'
assert cargo_child_env(dict(base, PLANGRAPH_RUST_BUILD_INCREMENTAL='false'))['CARGO_INCREMENTAL'] == '0'
assert cargo_child_env(dict(base, CARGO_INCREMENTAL='0'))['CARGO_INCREMENTAL'] == '1'
assert cargo_child_env(dict(base, PLANGRAPH_SCCACHE_CACHE_SIZE='5G'))['SCCACHE_CACHE_SIZE'] == '5G'
output = home/'github-env'
with patch.dict(os.environ, dict(base, CI='true')):
    assert main(['--cargo-cache-env', str(output)]) == 0
settings = dict(line.split('=', 1) for line in output.read_text().splitlines())
assert settings.pop('CARGO_INCREMENTAL') == '0'
assert settings == {key: wrapped[key] for key in (
    'RUSTC_WRAPPER', 'SCCACHE_DIR', 'SCCACHE_CACHE_SIZE')}
missing = dict(PATH=str(home/'missing'), RUSTC_WRAPPER='sccache')
for _ in range(2):
    assert cargo_child_env(missing).get('RUSTC_WRAPPER', '') == ''
assert os.environ.get('RUSTC_WRAPPER') != wrapped['RUSTC_WRAPPER']
"#,
        )
        .arg(&tools)
        .output()
        .unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{stderr}");
    assert_eq!(stderr.matches("sccache unavailable").count(), 1, "{stderr}");
}
