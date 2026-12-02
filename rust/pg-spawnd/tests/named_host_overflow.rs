#![cfg(unix)]
#[path = "common/binary.rs"]
mod binary;
#[path = "common/named_host_policy.rs"]
mod policy;
use policy::host_policy_cases;

#[path = "../../test_support/python.rs"]
mod test_python;

#[test]
fn named_host_policy_at_overflow_transport() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let output = test_python::command()
        .current_dir(&root)
        .env("PYTHONPATH", root.join("src"))
        .env("PATH", std::env::join_paths(
            std::iter::once(std::path::PathBuf::from(binary::spawnd()).parent().unwrap().to_owned())
                .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap()))
        ).unwrap())
        .args(["-c", r#"
from pathlib import Path
from unittest.mock import patch
import json, os, shlex, subprocess, sys, tempfile
from plangraph.spawner import overflow

with tempfile.TemporaryDirectory() as directory:
    policy_path = Path(directory) / 'fleet-launch-policy.json'
    host = {'ssh': 'fixture-ssh', 'repo': '/fixture/repo', 'spawner_src': '/fixture/src'}
    real_run = subprocess.run
    commands = []
    def run(argv, **kwargs):
        if argv[0] == 'ssh':
            command = argv[-1]
            commands.append(command)
            if command == 'mktemp -d':
                return subprocess.CompletedProcess(argv, 0, '/fixture/staging')
            markers = [word for word in shlex.split(command) if word.startswith('PLANGRAPH_RECEIPT_')]
            if markers:
                assert 'PLANGRAPH_PLACED_HOST=fixture-host' in command
                assert '--leg fixture-leg' in command
                stdout = '\n'.join([markers[0], '{"run_id":"run-fixture","status":"running"}', markers[1]])
                return subprocess.CompletedProcess(argv, 0, stdout)
            return subprocess.CompletedProcess(argv, 0, '')
        if argv[0] == 'scp':
            return subprocess.CompletedProcess(argv, 0, '')
        return real_run(argv, **kwargs)
    with patch.dict(os.environ, {'FLEET_HOST_POLICY': str(policy_path),
                                 'PLANGRAPH_PLACED_HOST': 'fixture-host'}), patch.object(subprocess, 'run', run):
        for policy, accepted in json.loads(sys.argv[1]):
            policy_path.write_text(json.dumps(policy))
            commands.clear()
            try:
                reply = overflow.remote_spawn('fixture-host', host, {}, 'fixture', ['--leg', 'fixture-leg'])
            except overflow.RemoteRefusal as exc:
                assert not accepted and 'placement is on' in str(exc) and 'fixture-host' in str(exc), (policy, str(exc))
                assert not commands, commands
            else:
                assert accepted and reply['run_id'] == 'run-fixture', (policy, reply)
        policy_path.write_text('{"hosts":[{"name":"fixture-host"}]}')
        reply = overflow.remote_spawn('fixture-host', host, {}, 'fixture', ['--leg', 'fixture-leg'], automatic=True)
        assert reply['run_id'] == 'run-fixture', reply
"#,
            &serde_json::to_string(&host_policy_cases()).unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
