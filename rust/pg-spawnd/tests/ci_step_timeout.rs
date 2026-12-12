//! CI regressions execute the workflow's real bounded runner.
#[cfg(test)]
#[path = "../../test_support/python.rs"]
mod test_python;

use saphyr::{LoadableYamlNode, Yaml};
use std::path::Path;
#[cfg(unix)]
fn python(source: &str, script: &str) {
    python_with(source, script, &[]);
}

#[cfg(unix)]
fn python_with(source: &str, script: &str, envs: &[(&str, &Path)]) {
    let output = test_python::command()
        .args(["-c", source])
        .env("BOUNDED_STEP_SCRIPT", script)
        .envs(envs.iter().copied())
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn text<'a>(node: Option<&'a Yaml<'a>>) -> &'a str {
    node.and_then(Yaml::as_str).unwrap_or("")
}

fn minutes(node: Option<&Yaml>) -> Option<i64> {
    node.and_then(Yaml::as_integer)
}

/// Recognize the workflow's test runner commands, including leading environment assignments.
fn runs_pytest(script: &str) -> bool {
    script.replace("\\\n", "").lines().any(|line| {
        let Some(words) = shlex::split(line) else {
            return false;
        };
        let mut args = words
            .iter()
            .map(String::as_str)
            .skip_while(|arg| arg.contains('='));
        match args.next() {
            Some("pytest") => true,
            Some("python" | "python3") => match args.next() {
                Some("-m") => args.next() == Some("pytest"),
                Some(script) => {
                    // This is a command read from YAML, never a script opened by the test.
                    let path = Path::new(script);
                    path.extension().is_some_and(|extension| extension == "py")
                        && path.with_extension("").ends_with("tools/affected_tests")
                        && args.any(|arg| arg == "--run")
                }
                _ => false,
            },
            _ => false,
        }
    })
}

#[test]
fn distinguishes_test_runs_from_timing_artifacts_and_plan_reads() {
    for script in [
        "pytest -q",
        "PYTEST_SHARD= python -m pytest --collect-only",
        "python3 tools/affected_tests.py --run",
        "python ./tools/affected_tests.py --run",
    ] {
        assert!(runs_pytest(script), "{script}");
    }
    for script in [
        r#"gh run download "$run" --pattern "pytest-durations-*-*""#,
        r#"echo "pytest timings were unavailable""#,
        "python tools/affected_tests.py --files-only > plan.json",
        "python scripts/affected_tests.py --run",
        "python tools/affected_tests.sh --run",
    ] {
        assert!(!runs_pytest(script), "{script}");
    }
}

#[test]
fn every_pytest_step_has_a_timeout_below_its_job() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/workflows/tests.yml");
    let source = std::fs::read_to_string(path).unwrap();
    let docs = Yaml::load_from_str(&source).unwrap();
    let jobs = docs[0]
        .as_mapping_get("jobs")
        .unwrap()
        .as_mapping()
        .unwrap();
    let mut seen = 0;
    for (name, job) in jobs {
        let name = name.as_str().unwrap();
        let job_limit = minutes(job.as_mapping_get("timeout-minutes")).unwrap_or(360);
        let steps = job.as_mapping_get("steps").and_then(Yaml::as_sequence);
        for step in steps.into_iter().flatten() {
            let with = step.as_mapping_get("with");
            let script = format!(
                "{}\n{}",
                text(step.as_mapping_get("run")),
                text(with.and_then(|with| with.as_mapping_get("command")))
            );
            let invokes_pytest =
                text(step.as_mapping_get("name")).starts_with("pytest (") || runs_pytest(&script);
            if !(name.starts_with("pytest") || invokes_pytest) {
                continue;
            }
            seen += 1;
            let limit = minutes(step.as_mapping_get("timeout-minutes")).unwrap_or(0);
            assert!(0 < limit && limit < job_limit, "{name}: {step:?}");
            let bounded = text(step.as_mapping_get("uses")) == "./.github/actions/bounded-step";
            if invokes_pytest {
                assert!(bounded, "{name}: {step:?}");
            }
            if bounded {
                let seconds = with.and_then(|with| with.as_mapping_get("seconds"));
                let seconds = seconds
                    .and_then(Yaml::as_integer)
                    .or_else(|| text(seconds).parse().ok())
                    .unwrap();
                assert!(
                    0 < seconds + 1 && seconds + 1 < limit * 60,
                    "{name}: {step:?}"
                );
            }
        }
    }
    assert!(seen >= 20, "{seen}");
}

#[cfg(unix)]
fn bounded_step_script() -> String {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/actions/bounded-step/action.yml");
    let source = std::fs::read_to_string(path).unwrap();
    let docs = Yaml::load_from_str(&source).unwrap();
    let step = &docs[0]
        .as_mapping_get("runs")
        .and_then(|runs| runs.as_mapping_get("steps"))
        .and_then(Yaml::as_sequence)
        .unwrap()[0];
    let script = text(step.as_mapping_get("run"));
    assert!(!script.is_empty(), "bounded-step action has no run script");
    script.to_owned()
}

#[cfg(unix)]
#[test]
fn bounded_step_keeps_logs_and_exit_status_without_inheriting_a_pipe() {
    // The action's run script is read here, so the Python body needs no YAML module.
    let script = bounded_step_script();
    python(
        r#"
import os, pathlib, signal, subprocess, tempfile, time
script = os.environ['BOUNDED_STEP_SCRIPT']
with tempfile.TemporaryDirectory() as tmp:
    env = dict(os.environ, RUNNER_TEMP=tmp, CI_STEP_SECONDS='0.2s')
    def run(command):
        return subprocess.run(['bash', '-euo', 'pipefail', '-c', script],
            env=dict(env, CI_STEP_COMMAND=command), capture_output=True, text=True, timeout=5)
    for command, code in [('echo success', 0), ('echo failure >&2; exit 17', 17)]:
        result = run(command)
        assert result.returncode == code, result
        assert command.split()[1] in result.stdout, result
    result = run('echo refusing-term; trap \"\" TERM; while :; do :; done')
    assert result.returncode == 137, result
    assert 'refusing-term' in result.stdout, result
    # A detached descendant retains stdout but must not hold the runner's pipe.
    try:
        started = time.monotonic()
        result = run("echo before-hang; setsid bash -c 'echo $$ > \"$RUNNER_TEMP/escaped.pid\"; trap \"\" TERM; while :; do :; done' & wait")
        assert result.returncode in (124, 137), result
        assert time.monotonic() - started < 5
        assert 'before-hang' in result.stdout, result
        logs = list(pathlib.Path(tmp).glob('ci-step.*.log'))
        assert any('before-hang' in log.read_text() for log in logs), logs
    finally:
        pidfile = pathlib.Path(tmp, 'escaped.pid')
        if pidfile.exists():
            os.killpg(int(pidfile.read_text()), signal.SIGKILL)
"#,
        &script,
    );
}

#[cfg(unix)]
#[test]
fn bounded_step_prints_slowest_tests_and_records_telemetry_on_timeout() {
    let script = bounded_step_script();
    python(
        r#"
import json, os, pathlib, subprocess, tempfile
script = os.environ['BOUNDED_STEP_SCRIPT']
with tempfile.TemporaryDirectory() as tmp:
    slowest = pathlib.Path(tmp, 'slowest.txt')
    slowest.write_text('Slowest completed tests:\n  12.34s tests/test_slow.py::test_a\n', encoding='utf-8')
    telemetry = pathlib.Path(tmp, 'telemetry.json')
    env = dict(
        os.environ,
        RUNNER_TEMP=tmp,
        CI_STEP_SECONDS='0.2s',
        CI_STEP_COMMAND='trap "" TERM; while :; do :; done',
        PYTEST_SHARD='1/3',
        PYTEST_SHARD_SLOWEST_OUT=str(slowest),
        PYTEST_SHARD_TELEMETRY_OUT=str(telemetry),
    )
    result = subprocess.run(['bash', '-euo', 'pipefail', '-c', script],
                            env=env, capture_output=True, text=True, timeout=5)
    assert result.returncode == 137, result
    assert '12.34s tests/test_slow.py::test_a' in result.stdout, result.stdout
    assert 'SHARD_TELEMETRY ' in result.stdout, result.stdout
    data = json.loads(telemetry.read_text(encoding='utf-8'))
    assert data['shard'] == '1/3'
    assert data['exit_status'] == 137
    assert data['bound_seconds'] == 0.2
    assert data['wall_seconds'] >= 0.1
    assert data['bound_fraction'] >= 0.5
"#,
        &script,
    );
}

#[cfg(unix)]
#[test]
fn bounded_step_telemetry_falls_back_when_date_lacks_nanoseconds() {
    let script = bounded_step_script();
    let dir = tempfile::tempdir().unwrap();
    // The shim comes from the shared writer; the Python side only runs the step against it.
    let shim_dir = dir.path().join("bin");
    std::fs::create_dir(&shim_dir).unwrap();
    pg_worker_core::executable_test_support::write_executable(
        shim_dir.join("date"),
        "#!/bin/sh\nif [ \"$1\" = \"+%s%N\" ]; then echo \"1700000000N\"; else echo \"1700000000\"; fi\n",
    );
    python_with(
        r#"
import json, os, pathlib, subprocess
script = os.environ['BOUNDED_STEP_SCRIPT']
tmp = os.environ['STEP_TMP']
if True:
    shim_dir = pathlib.Path(tmp, 'bin')
    telemetry = pathlib.Path(tmp, 'telemetry.json')
    env = dict(
        os.environ,
        PATH=f'{shim_dir}:{os.environ["PATH"]}',
        RUNNER_TEMP=tmp,
        CI_STEP_SECONDS='2',
        CI_STEP_COMMAND='true',
        PYTEST_SHARD='0/3',
        PYTEST_SHARD_TELEMETRY_OUT=str(telemetry),
    )
    result = subprocess.run(['bash', '-euo', 'pipefail', '-c', script],
                            env=env, capture_output=True, text=True, timeout=5)
    assert result.returncode == 0, result
    data = json.loads(telemetry.read_text(encoding='utf-8'))
    assert data['shard'] == '0/3'
    assert data['exit_status'] == 0
    assert data['wall_seconds'] == 0.0
"#,
        &script,
        &[("STEP_TMP", dir.path())],
    );
}
