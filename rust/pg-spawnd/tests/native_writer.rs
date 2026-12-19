//! End-to-end Python admission -> Rust worker -> native CLI, without a model seat.
#![cfg(unix)]
#[cfg(test)]
#[path = "../../test_support/python.rs"]
mod test_python;

#[path = "common/binary.rs"]
mod binary;
#[path = "native_writer_fixture/card.rs"]
mod card_fixture;
#[path = "native_writer_fixture/codex.rs"]
mod codex_fixture;
#[path = "native_writer_fixture/slices.rs"]
mod slices_fixture;
use std::{fs, path::Path, process::Command};

#[test]
fn native_build_target_refuses_before_checkout_and_keeps_admitted_pin() {
    let temp = tempfile::tempdir().unwrap();
    let run = temp.path().join("state/runs/run-buildtarget");
    let mount = temp.path().join("offline");
    fs::create_dir_all(&run).unwrap();
    let request = run.join("native-request.json");
    let record = run.join("record.json");
    let admitted = temp.path().join("admitted");
    fs::create_dir(&admitted).unwrap();
    let mounts = std::env::join_paths([&mount, &admitted]).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_pg-spawnd"))
        .args(["host", "build-target"])
        .env("HOME", temp.path())
        .env("XDG_CONFIG_HOME", temp.path().join("config"))
        .env("PLANGRAPH_BUILD_MOUNTS", &mounts)
        .env("PG_TEST_BUILD_MOUNT", &admitted)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let pin: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    for carry in [false, true] {
        let mut input = serde_json::json!({"record_path":record, "prompt":"brief",
            "record":{"repo":temp.path(), "run_id":"run-buildtarget", "tool_path":"/missing"}});
        if carry {
            input["cargo_build"] = serde_json::json!(pin);
        }
        fs::write(&request, input.to_string()).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_pg-spawnd"))
            .arg("native-writer")
            .arg(&request)
            .env("HOME", temp.path())
            .env("XDG_CONFIG_HOME", temp.path().join("config"))
            .env_remove("PLANGRAPH_WORKTREE_MOUNTS")
            .env_remove("PLANGRAPH_DISK_MIN_FREE_PERCENT")
            .env(
                "PLANGRAPH_BUILD_MOUNTS",
                if carry {
                    mounts.as_os_str()
                } else {
                    mount.as_os_str()
                },
            )
            .env("PG_TEST_BUILD_MOUNT", &admitted)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let row: serde_json::Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
        if carry {
            assert_eq!(row["cargo_build"], serde_json::json!(pin));
        } else {
            assert_eq!(row["status"], "refused");
            assert_eq!(row["exit_code"], 8);
            assert_eq!(
                row["reason"],
                format!(
                    "disk_low: no work mount meets 5 GiB and 10% free ({}: work mount unavailable)",
                    mount.display()
                )
            );
        }
        assert!(!run.join("worktree").exists());
        assert!(!mount.exists());
    }
}

fn git(repo: &Path, args: &[&str]) -> String {
    let out = pg_worker_core::git_test_support::command(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().into()
}
// Re-exec instead of changing process-global Git variables beside parallel tests.
#[test]
fn hook_git_environment_leaves_sentinel_unchanged() {
    use pg_worker_core::git_test_support::command;
    const GIT_ENTRY: &str = ".git";
    let sentinel = tempfile::tempdir().unwrap();
    for args in [
        vec!["init", "-qb", "main"],
        vec!["commit", "--allow-empty", "-qm", "sentinel"],
    ] {
        assert!(command(sentinel.path())
            .args(args)
            .status()
            .unwrap()
            .success());
    }
    let snapshot = || {
        let mut bytes = fs::read(sentinel.path().join(".git/config")).unwrap();
        for args in [
            vec!["rev-parse", "HEAD"],
            vec!["worktree", "list", "--porcelain"],
        ] {
            let output = command(sentinel.path()).args(args).output().unwrap();
            assert!(output.status.success());
            bytes.extend(output.stdout);
        }
        bytes
    };
    let before = snapshot();
    let fixture = tempfile::tempdir().unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "hook_git_environment_fixture_child",
            "--nocapture",
        ])
        .env("PG_GIT_ISOLATION_FIXTURE", fixture.path())
        .env("GIT_DIR", sentinel.path().join(GIT_ENTRY))
        .env("GIT_WORK_TREE", sentinel.path())
        .env("GIT_COMMON_DIR", sentinel.path().join(GIT_ENTRY))
        .env("GIT_INDEX_FILE", sentinel.path().join(".git/index"))
        .output()
        .unwrap();
    assert_eq!(
        snapshot(),
        before,
        "fixture mutated sentinel config, HEAD or worktrees"
    );
    assert!(output.status.success(), "{output:?}");
    assert!(fixture.path().join(".git/config").is_file());
}

#[test]
fn hook_git_environment_fixture_child() {
    let Some(root) = std::env::var_os("PG_GIT_ISOLATION_FIXTURE") else {
        return;
    };
    let root = Path::new(&root);
    git(root, &["init", "-qb", "main"]);
    git(root, &["config", "user.name", "fixture only"]);
    git(root, &["config", "user.email", "fixture@example.invalid"]);
    git(
        root,
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-qm",
            "fixture",
        ],
    );
}

#[test]
fn native_writer_pushed_base_handshake_review_resume_and_record() {
    native_writer_fixture(false, false, None);
}
#[test]
fn native_writer_ignores_host_admission_policy() {
    native_writer_fixture(true, false, None);
}
#[test]
fn native_writer_spawn_finds_nvm_codex_outside_systemd_path() {
    native_writer_fixture(false, true, None);
}

#[test]
fn native_writer_defines_deferred_slices_before_review() {
    native_writer_fixture(false, true, Some(true));
}

#[test]
fn native_writer_defines_deferred_slices_without_tcp() {
    native_writer_fixture(false, true, Some(false));
}

fn native_writer_fixture(hostile_policy: bool, systemd_path: bool, slices: Option<bool>) {
    let fixture = tempfile::Builder::new()
        .prefix("native-writer-e2e-")
        .tempdir()
        .unwrap();
    let dir = fixture.path().to_path_buf();
    let build_mount = dir.join("build-mount");
    fs::create_dir(&build_mount).unwrap();
    fs::write(
        dir.join("write-status-command.json"),
        card_fixture::command("write_status"),
    )
    .unwrap();
    let remote = dir.join("remote.git");
    let repo = dir.join("checkout");
    fs::create_dir_all(&repo).unwrap();
    git(&dir, &["init", "--bare", remote.to_str().unwrap()]);
    git(&repo, &["init", "-b", "main"]);
    fs::create_dir_all(repo.join("tools")).unwrap();
    fs::write(
        repo.join("tools/check_file_size.py"),
        r#"import json, os, pathlib, subprocess
record = json.loads((pathlib.Path.cwd().parent / 'record.json').read_text())
assert os.environ['PATH'] == record['tool_path']
assert pathlib.Path('writer-path').read_text() == record['tool_path']
assert subprocess.check_output(['cargo'], text=True).strip() == 'fixture cargo'
for tool in ('cargo', 'git', 'codex'):
    import shutil
    assert shutil.which(tool) == record['resolved_tools'][tool]
"#,
    )
    .unwrap();
    for gate in ["check_new_code_lang.py", "check_changelog_docs.py"] {
        fs::write(repo.join("tools").join(gate), "").unwrap();
    }
    git(&repo, &["add", "tools"]);
    git(
        &repo,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "base",
        ],
    );
    git(
        &repo,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    if slices.is_some() {
        git(
            &remote,
            &["fetch", repo.to_str().unwrap(), "main:refs/heads/main"],
        );
        git(&repo, &["fetch", "origin", "main"]);
    } else {
        git(&repo, &["push", "origin", "main"]);
    }
    let base = git(&repo, &["rev-parse", "HEAD"]);
    let bin = dir.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let home = dir.join("home");
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../src")
        .canonicalize()
        .unwrap();
    let venv = dir.join("review-venv");
    let created = test_python::command()
        .args(["-m", "venv", "--without-pip", "--system-site-packages"])
        .arg(&venv)
        .output()
        .unwrap();
    assert!(created.status.success(), "{created:?}");
    let imports = ".git/fixture-python-src";
    std::os::unix::fs::symlink(source, repo.join(imports)).unwrap();
    card_fixture::write_local_registry(&home, &repo, &venv.join("bin/python"), imports);
    let codex = if systemd_path {
        let node_bin = home.join(".nvm/versions/node/v24.19.0/bin");
        fs::create_dir_all(&node_bin).unwrap();
        let node = node_bin.join("node");
        pg_worker_core::executable_test_support::write_executable(
            &node,
            "#!/bin/sh\nexec /usr/bin/env python3 \"$@\"\n",
        );
        let codex = node_bin.join("codex");
        let (_, script) = codex_fixture::CODEX.split_once('\n').unwrap();
        pg_worker_core::executable_test_support::write_executable(
            &codex,
            format!("#!/usr/bin/env node\n{script}"),
        );
        codex
    } else {
        let codex = bin.join("codex");
        pg_worker_core::executable_test_support::write_executable(&codex, codex_fixture::CODEX);
        codex
    };
    let spawnd = if systemd_path {
        env!("CARGO_BIN_EXE_pg-spawnd")
    } else {
        binary::spawnd()
    };
    std::os::unix::fs::symlink(spawnd, bin.join("pg-spawnd")).unwrap();
    // Stub spawner CLI: one review run per call, its verdict in the run's live.log.
    let review_cli = dir.join("review-cli.py");
    fs::write(&review_cli, r#"import json, pathlib, subprocess, sys, time, uuid
argv = sys.argv[1:]
value = lambda flag: argv[argv.index(flag) + 1]
assert value('--role') == 'review' and value('--exclude-family') == 'openai', argv
assert value('--leg') == 'claude-sonnet-5-5-high', argv
assert value('--override-reason') == 'D-6550 fixture credential review' and '--no-fallthrough' in argv, argv
card = json.loads(value('--card'))
head = card['diff_ref']['head']
prompt = pathlib.Path(value('--prompt-file')).read_text()
run_id = 'run-' + uuid.uuid4().hex
run = pathlib.Path(value('--state')) / 'runs' / run_id
run.mkdir(parents=True)
assert card['review_workspace'] and '--cwd' not in argv
assert card['item_key'] == 'demo:FIXTURE' and card['native_writer_run'].startswith('run-'), card
assert __import__('os').environ['PLANGRAPH_HOST_NAME'] == 'fixture', card
if __import__('os').environ.get('FIXTURE_SLICES_CLI'):
    writer = run.parent / card['native_writer_run'] / 'record.json'
    writer = json.loads(writer.read_text())
    handoff = writer['writer_slices']
    keys = [] if pathlib.Path(writer['writer_status_path']).name == 'stale.txt' else [
        'plangraph:EXAMPLE-SLICE', 'plangraph:SECOND-SLICE']
    assert handoff == {'head':head, 'report':{'created':keys, 'existing':[]}}, handoff
marker = subprocess.check_output(['git', 'show', head + ':writer.txt'], text=True)
if 'late marker' in marker:
    receipt = dict(run_id=run_id, status='running', started=time.time())
    (run / 'record.json').write_text(json.dumps(receipt))
    print(json.dumps(receipt))
    sys.exit(0)
if 'client marker' in marker and '----- previous review -----' in prompt:
    assert 'HIGH writer.txt:1 - fixture finding' in prompt, prompt
    print(json.dumps(dict(run_id=run_id, status='failed',
        stderr_tail=f'REVIEW {run_id} FAIL client_missing /fixture/codex')))
    sys.exit(10)
if 'reject marker' in marker or 'client marker' in marker:
    text = 'HIGH writer.txt:1 - fixture finding - ENTRY POINT writer.txt:1\nHEAD: ' + head + '\nVERDICT: REQUEST_CHANGES\n'
else:
    # A counted Sonnet review must report a test result to count as ACCEPT.
    tests = 'TESTS: cargo test -p fixture — 1 passed\n'
    text = 'FILES READ: writer.txt\n' + tests + 'HEAD: ' + head + '\nVERDICT: ACCEPT\n'
(run / 'live.log').write_text(json.dumps({'type':'result','is_error':False,'result':text}) + '\n')
(run / 'verdict.json').write_text(json.dumps(dict(status='skipped', reason='no Keeper access')))
print(json.dumps({'run_id':run_id,'status':'completed','head_sha':head,'host':'fixture-worker','item_key':card['item_key'],'overflow_remote':True,'stdout_tail':text,'chosen_leg':{'id':'claude-sonnet-5-5-high','harness':'claude','tool_mode':'tools'}}))
"#).unwrap();
    fs::create_dir_all(dir.join("supervisor-bin")).unwrap();
    // The fixture does not depend on free space on the host's /tmp mount.
    let df_script = "#!/bin/sh\nprintf 'fixture 0 0 10485760 0%% /\\n'\n";
    pg_worker_core::executable_test_support::write_executable(bin.join("df"), df_script);
    pg_worker_core::executable_test_support::write_executable(
        dir.join("supervisor-bin/df"),
        df_script,
    );
    // The shared exact-head fast checks the writer host runs (the real command is tested in plangraph-cli).
    pg_worker_core::executable_test_support::write_executable(
        bin.join("plangraph"),
        [
            "#!/bin/sh\n",
            "if [ \"$1\" = slices ] && [ -n \"${FIXTURE_SLICES_CLI:-}\" ]; then\n",
            "    exec \"$FIXTURE_SLICES_CLI\" \"$@\"\n",
            "fi\n",
            include_str!("fixtures/fake-plangraph-fast-checks.txt"),
        ]
        .concat(),
    );
    let cargo = bin.join("cargo");
    pg_worker_core::executable_test_support::write_executable(
        &cargo,
        "#!/bin/sh\necho 'fixture cargo'\n",
    );
    // Exercise the current tool and an older installation with the same lifecycle assertions.
    let legacy_nav = if hostile_policy { "yes" } else { "no" };
    pg_worker_core::executable_test_support::write_executable(
        bin.join("pg-ctx"),
        format!(
            r#"#!/bin/sh
[ "$1" = nav-build ] && [ "$2" = --commit ] && [ -n "$3" ] || exit 2
if [ "{legacy_nav}" = yes ]; then
    if [ "$4" = --default ]; then
        echo 'pg-ctx: usage: pg-ctx nav <key> | nav-build [--commit REV]' >&2
        exit 1
    fi
    [ "$#" = 3 ] || exit 2
else
    [ "$#" = 4 ] && [ "$4" = --default ] || exit 2
fi
printf '{{"index_identity":"fixture-index","index_commit":"%s","index":"fixture-index.json"}}\n' "$3"
"#
        ),
    );
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let runtime = home.join("runtime");
    fs::create_dir_all(&runtime).unwrap();
    let mut python = test_python::command();
    // Drop caller Git redirects first; the fixture HOME and Git config below override its paths.
    pg_worker_core::git_test_support::configure(&mut python, &dir);
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy();
        if name.starts_with("AUTOOS_")
            || name.starts_with("PLANGRAPH_")
            || name.starts_with("XDG_")
            || name.starts_with("GIT_CONFIG")
            || name.starts_with("FIXTURE_SLICES_")
            || matches!(
                name.as_ref(),
                "PYTHONHOME" | "PYTHONUSERBASE" | "PYTHONSTARTUP" | "PG_URL" | "PG_TOKEN_FILE"
            )
        {
            python.env_remove(&key);
        }
    }
    let keeper = slices
        .filter(|loopback| *loopback)
        .map(|_| slices_fixture::KeeperStub::start(&dir));
    if let Some(loopback) = slices {
        if let Some(keeper) = &keeper {
            keeper.configure(&mut python);
        }
        let wrapper = dir.join("fixture-slices-cli");
        slices_fixture::write_stock_wrapper(&wrapper);
        python
            .env("FIXTURE_SLICES_HARNESS", std::env::current_exe().unwrap())
            .env("FIXTURE_SLICES_CLI", wrapper)
            .env("FIXTURE_SLICES_LOOPBACK", if loopback { "1" } else { "0" })
            .env(
                "FIXTURE_SLICES_SKILL",
                include_str!("../../../skills/batch-writer/SKILL.md"),
            );
    }
    if hostile_policy {
        // Host disk policy must not divert this local lifecycle fixture into a queue.
        let config = dir.join("overflow-hosts.json");
        fs::write(
            &config,
            r#"{"hosts":{"fixture":{"orchestration_only":true}}}"#,
        )
        .unwrap();
        python
            .env("PLANGRAPH_DISK_FLOOR_GB", "1000000000")
            .env("PLANGRAPH_HOST_NAME", "fixture")
            .env("PLANGRAPH_OVERFLOW_HOSTS", config);
    }
    let inherited_path = if systemd_path {
        "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".into()
    } else {
        std::env::var("PATH").unwrap()
    };
    let out = python.current_dir(&root).env("PYTHONPATH", root.join("src"))
        .env("HOME", &home).env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_STATE_HOME", home.join(".local/state")).env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CACHE_HOME", home.join(".cache")).env("XDG_RUNTIME_DIR", &runtime)
        .env("GIT_CONFIG_NOSYSTEM", "1").env("GIT_CONFIG_GLOBAL", home.join(".gitconfig")).env("FIXTURE_HOME", &home)
        .env("PATH", format!("{}:{inherited_path}", bin.display()))
        .env_remove("NVM_DIR").env_remove("CODEX_HOME").env("FIXTURE_CODEX", &codex)
        .env("FIXTURE_SYSTEMD_PATH", if systemd_path { "1" } else { "0" })
        .env("FIXTURE_LEGACY_NAV", legacy_nav)
        .env("FIXTURE_NATIVE_CARD_CMD", card_fixture::command("emit_card"))
        .env("FIXTURE_BATCH_INPUT", include_str!("fixtures/batch-writer-input.txt"))
        .env("FIXTURE_BATCH_RUN_VALUES", include_str!("fixtures/batch-writer-run-values.txt").replace("$HOST", "fixture"))
        .env("GIT_AUTHOR_NAME", "Fixture").env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
        .env("GIT_COMMITTER_NAME", "Fixture").env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
        .env("NATIVE_BINARY", spawnd)
        .env("PG_TEST_BUILD_MOUNT", build_mount)
        .env("PLANGRAPH_NATIVE_REVIEW_CLI", serde_json::json!(["python3", review_cli]).to_string())
        .env("FIXTURE_DIR", &dir).env("FIXTURE_BASE", &base).env("PLANGRAPH_HOST_NAME", "fixture")
        .args(["-c", r#"
import asyncio, json, os, pathlib, time
from unittest.mock import patch
from plangraph.spawner.service import SpawnService
from plangraph.spawner.base_fresh import admitted_spawn
from plangraph.spawner import overflow, seat_spawn
root = pathlib.Path(os.environ['FIXTURE_DIR'])
original_exec = asyncio.create_subprocess_exec
async def different_supervisor_path(*args, **kwargs):
    if len(args) > 1 and args[1] == 'native-writer':
        kwargs['env'] = dict(kwargs.get('env', os.environ), PATH=str(root/'supervisor-bin') + ':/usr/bin:/bin')
    return await original_exec(*args, **kwargs)
# Isolation: no host config, state or credentials can be reached through HOME or XDG.
assert pathlib.Path.home() == pathlib.Path(os.environ['FIXTURE_HOME']), pathlib.Path.home()
for name in ('HOME', 'XDG_CONFIG_HOME', 'XDG_STATE_HOME', 'XDG_DATA_HOME', 'XDG_CACHE_HOME', 'XDG_RUNTIME_DIR'):
    assert os.path.realpath(os.environ[name]).startswith(os.path.realpath(root) + os.sep), (name, os.environ[name])
# Keys the fixture sets itself (isolation paths and, in the hostile-policy variant, host policy).
FIXTURE_KEYS = {'GIT_CONFIG_NOSYSTEM', 'GIT_CONFIG_GLOBAL', 'GIT_CONFIG_SYSTEM', 'XDG_CONFIG_HOME', 'XDG_STATE_HOME', 'XDG_DATA_HOME', 'XDG_CACHE_HOME', 'XDG_RUNTIME_DIR', 'PLANGRAPH_DISK_FLOOR_GB', 'PLANGRAPH_HOST_NAME', 'PLANGRAPH_OVERFLOW_HOSTS', 'PLANGRAPH_NATIVE_REVIEW_CLI'}
assert not [k for k in os.environ if k.startswith(('AUTOOS_', 'PLANGRAPH_', 'XDG_', 'GIT_CONFIG')) and k not in FIXTURE_KEYS], sorted(os.environ)

def verify_slice_retry(record, cli):
    import subprocess
    head = record['final_head']
    keys = ['plangraph:EXAMPLE-SLICE', 'plangraph:SECOND-SLICE']
    assert record['writer_slices'] == {'head':head, 'report':{'created':keys, 'existing':[]}}, record
    path = pathlib.Path(record['writer_slices_path'])
    assert path == pathlib.Path(record['writer_status_path']).with_suffix('.slices.json'), record
    untouched = root/'incomplete-status.txt'
    for text in (f'HEAD: {head}\n', f'batch DONE\nHEAD: {"0" * 40}\n',
                 f'BLOCKED fixture\nbatch DONE\nHEAD: {head}\n'):
        untouched.write_text(text)
        gated = subprocess.run([cli, 'slices', 'define', str(path), '--status',
            str(untouched), '--head', head], capture_output=True, text=True)
        assert gated.returncode == 0 and json.loads(gated.stdout) == {'created':[], 'existing':[]}, gated
    retry = subprocess.run([cli, 'slices', 'define', str(path)], capture_output=True, text=True)
    assert retry.returncode == 0 and json.loads(retry.stdout) == {'created':[], 'existing':keys}, retry
    incomplete = json.loads(path.read_text())
    incomplete['items'].append({'title':'Titles-only slice'})
    invalid = root/'incomplete-slices.json'
    invalid.write_text(json.dumps(incomplete))
    refusal = subprocess.run([cli, 'slices', 'define', str(invalid)], capture_output=True, text=True)
    assert refusal.returncode == 2, refusal
    for name in ('Titles-only slice', 'project', 'id', 'kind', 'under', 'slice_parent',
                 'priority', 'Why:', 'How:', 'done_criteria'):
        assert name in refusal.stderr, refusal
    invalid.write_text(json.dumps({'items':[{
        'key':'plangraph:STALE', 'kind':'task', 'title':'Legacy slice',
        'description':'Done when: A fixture passes.'}]}))
    stale = subprocess.run([cli, 'slices', 'define', str(invalid)], capture_output=True, text=True)
    assert stale.returncode == 2 and all(field in stale.stderr for field in
        ('Legacy slice', 'project', 'id', 'kind (lane)', 'Why:', 'done_criteria')), stale

def check_slice_handoff():
    import subprocess
    launcher = os.environ['NATIVE_BINARY']
    cli = os.environ['FIXTURE_SLICES_CLI']
    tool_path = str(pathlib.Path(os.environ['FIXTURE_CODEX']).parent)
    tool_env = dict(os.environ, PATH=tool_path + os.pathsep + os.environ['PATH'])
    probe = subprocess.run([launcher, 'native-tools', '--check-sandbox'], env=tool_env,
        capture_output=True, text=True, timeout=20, check=True)
    tools = json.loads(probe.stdout)
    assert tools['sandbox_ok'], tools['sandbox_error']
    state = root/'state'
    prefix, payload = os.environ['FIXTURE_BATCH_INPUT'].replace('\r\n', '\n').split('\n', 1)
    batch = json.loads(payload)
    batch['items'][0]['brief'] += ('\ndeferred slices fixture\n## Fixture skill source\n'
        + os.environ['FIXTURE_SLICES_SKILL'] + '\n## End fixture skill source\nThe fixture skill source ends here.')
    for name in ('stale', 'writer'):
        run_id = 'run-slices' + name
        run = state/'runs'/run_id
        run.mkdir(parents=True)
        record_path = run/'record.json'
        card = json.loads(subprocess.check_output(json.loads(os.environ['FIXTURE_NATIVE_CARD_CMD']), env=dict(os.environ, PG_TEST_NATIVE_CARD=name)).splitlines()[-1])
        item = batch['items'][0]
        original = item['brief']
        if name == 'stale':
            item['brief'] += '\ndeferred slices stale head'
        prompt = prefix + '\n' + json.dumps(batch)
        item['brief'] = original
        admitted = subprocess.run([launcher, 'lane-admit', '--state', str(state)],
            input=json.dumps(dict(card=card, prompt=prompt)),
            capture_output=True, text=True, timeout=20, check=True)
        card = json.loads(admitted.stdout)
        record = dict(run_id=run_id, repo=card['repo'], base_ref=card['base_ref'],
            item_key=card['item_key'], item_keys=card['item_keys'], run_kind='native-codex',
            role='implement', writer_family='openai', host='fixture', status='running',
            started=time.time(), **tools)
        request = run/'native-request.json'
        request.write_text(json.dumps(dict(record_path=str(record_path), record=record,
            card=card, prompt=prompt)))
        result = subprocess.run([launcher, 'native-writer', str(request)],
            capture_output=True, text=True, timeout=90)
        assert result.returncode == 0, result.stderr
        record = json.loads(record_path.read_text())
        assert record['status'] == 'completed' and record['base_admitted'] is True, record
        assert record['review']['head'] == record['final_head'] and record['review']['verdict'] == 'ACCEPT', record
        if name == 'stale':
            assert record['writer_slices'] == {'head':record['final_head'],
                'report':{'created':[], 'existing':[]}}, record
        else:
            verify_slice_retry(record, cli)

def assert_checked_head(record):
    head, base = record['final_head'], record['base_sha']
    basis = dict(head=head, base=base, upstream_floor=base, diff_base=base,
                 main=base, observed_main=base, mode='current')
    assert record['review_base'] == basis, record
    assert record['fast_checks'] == dict(head=head, status='passed', review_base=basis), record

def controller_capacity_releases_its_queued_writer():
    from plangraph.spawner import host_ready
    state = root/'controller-state'
    service = SpawnService(state=state)
    profile = dict(id='fixture', orchestration_only=True, writer_places=1)
    card = dict(run_kind='native-codex', repo=str(root/'checkout'), item_key='demo:WAITING')
    options = dict(role='implement', prompt='fixture')
    held = dict(run_id='run-controller', run_kind='native-codex', role='implement',
                status='running', item_key='demo:HOLDER', started=time.time())
    service._save(held)
    def free_place(_delay):
        queued = [row for row in service.ps()['runs'] if row['status'] == 'queued']
        assert len(queued) == 1 and queued[0]['queue_position'] == 1, queued
        assert queued[0]['reason'] == 'no_writer_place', queued
        service._save(dict(held, status='completed', ended=time.time()))
    with patch.dict(os.environ, PLANGRAPH_ADMISSION_WAIT_S='60'), (
         patch('plangraph.fleet_snapshot._projection_binary', return_value=os.environ['NATIVE_BINARY'])), (
         patch.object(overflow, 'registry_caps', return_value={'self':'fixture','hosts':[profile]})), (
         patch.object(overflow, 'placement_config', return_value={'hosts':{}})), (
         patch.object(overflow, 'local_health_refusal', return_value=None)), (
         patch.object(seat_spawn, 'resources', return_value=(0, 50000))), (
         patch.object(host_ready, 'local_disk_admission', return_value=(None, None))), (
         patch.object(seat_spawn, '_sleep', side_effect=free_place)) as wait:
        assert service.admit_spawn(options, card=card) is None
        wait.assert_called_once()
        assert options['_placement']['host'] == 'fixture', options

async def check():
    controller_capacity_releases_its_queued_writer()
    service = SpawnService(state=root/'state')
    from plangraph.routing_errors import SpawnRefused
    refusal = service.save_refusal(SpawnRefused('base_stale: fixture'))
    assert service.result(refusal['run_id'])['next_step'] == 'git fetch && git merge origin/main'
    card = json.loads(__import__('subprocess').check_output(json.loads(os.environ['FIXTURE_NATIVE_CARD_CMD']), env=dict(os.environ, PG_TEST_NATIVE_CARD='lifecycle')).splitlines()[-1])
    with patch('plangraph.fleet_snapshot._projection_binary', return_value=os.environ['NATIVE_BINARY']), (
         patch.object(seat_spawn, 'resources', return_value=(0, 50000))), (
         patch.object(overflow, 'local_writer_hardware', return_value=(8, 12288))):
        prompt = 'brief marker'
        if os.environ['FIXTURE_SYSTEMD_PATH'] == '1':
            # A heading inside an item body looks like an assignment but assigns nothing.
            prefix, payload = os.environ['FIXTURE_BATCH_INPUT'].replace('\r\n', '\n').split('\n', 1)
            batch = json.loads(payload)
            batch['items'][0]['brief'] += '\n### demo:BODYONLY | a heading inside the item body\nBody text of the section.'
            # A second member that only the typed batch names: the card carries demo:FIXTURE alone.
            batch['items'].append(dict(key='demo:SECOND', title='second member', brief='Why: second member of the batch'))
            prompt = prefix + '\n' + json.dumps(batch)
        run = await admitted_spawn(service, dict(card=card, prompt=prompt))
        assert run.get('base_admitted') or run['status'] != 'running', run
        assert run['run_id'] in service.tasks, run
        await service.tasks[run['run_id']]
    record = service.result(run['run_id'])
    assert record['status'] == 'completed', record
    # The launch boundary admitted the keys and the supervisor published the mark.
    assert record['item_keys'] == (['demo:FIXTURE', 'demo:SECOND'] if os.environ['FIXTURE_SYSTEMD_PATH'] == '1' else ['demo:FIXTURE']) and record['lane_admitted'] is True, record
    assert record['base_sha'] == os.environ['FIXTURE_BASE'], record
    index = record['nav_index']
    assert index['index_commit'] == record['base_sha'] and index['index_identity'] == 'fixture-index', index
    if os.environ['FIXTURE_LEGACY_NAV'] == 'yes':
        assert 'does not support --default' in index['warning'], index
    else:
        assert 'warning' not in index, index
    assert record['final_head'] != record['base_sha'], record
    assert record['host'] and record['exit_code'] == 0, record
    assert record['session_id'] == 'fixture-session' and record['resumes'] == 0, record
    assert record['review']['verdict'] == 'ACCEPT' and record['review']['head'] == record['final_head'], record
    assert record['review']['host'] == 'fixture-worker' and record['review']['item_key'] == 'demo:FIXTURE', record
    assert record['review_test_status'] == 'reported', record
    review_text = pathlib.Path(record['review']['path']).read_text()
    assert [line for line in review_text.splitlines() if line.startswith('TESTS:')] == [
        'TESTS: cargo test -p fixture — 1 passed'], review_text
    assert record['review']['leg'] == 'claude-sonnet-5-5-high' and record['review']['harness'] == 'claude' and record['status_line'] == 'DONE', record
    assert_checked_head(record)
    assert pathlib.Path(record['cwd']).is_dir(), record
    if os.environ['FIXTURE_SYSTEMD_PATH'] == '1':
        brief = record['manifest']['brief']
        assert '\n# Items\n' in brief, brief
        assert '# Run values' + brief.split('# Run values', 1)[1] == os.environ['FIXTURE_BATCH_RUN_VALUES'], brief
        expected = pathlib.Path(os.environ['FIXTURE_CODEX'])
        assert str(expected.parent) not in os.environ['PATH'].split(os.pathsep)
        assert pathlib.Path(record['resolved_tools']['codex']) == expected, record
        assert str(expected.parent) in record['tool_path'].split(os.pathsep), record
        # The record the real supervisor published, held again: the follow-up launches meet it.
        assert '### demo:BODYONLY' in brief and record['item_keys'] == ['demo:FIXTURE', 'demo:SECOND'], record
        held = dict(record, status='running', pid=os.getpid(), supervisor_pid=os.getpid())
        for field in ['ended', 'exit_code', 'pid_start', 'supervisor_pid_start']:
            held.pop(field, None)
        service._path(run['run_id']).write_text(json.dumps(held))
        from plangraph.routing_errors import SpawnRefused
        follow = dict(run_kind='native-codex', repo=str(root/'checkout'))
        with patch('plangraph.fleet_snapshot._projection_binary', return_value=os.environ['NATIVE_BINARY']):
            assert overflow.lane_admit(service, follow, '### demo:BODYONLY | body only\nWhy: x\n')['item_keys'] == ['demo:BODYONLY']
            # Each genuine member is refused by the published record: demo:SECOND is in no card.
            for member in ('demo:FIXTURE', 'demo:SECOND'):
                try:
                    overflow.lane_admit(service, follow, '### ' + member + ' | member\nWhy: x\n')
                except SpawnRefused as exc:
                    assert member + ' is held by live lane ' in str(exc), exc
                else:
                    raise AssertionError('the genuine batch member was admitted: ' + member)
        return
    # A remote ref that is absent must never resolve the local-only branch.
    subprocess = __import__('subprocess')
    prompt_file = root/'external-fix.md'
    prompt_file.write_text('brief marker external fix')
    resumed = subprocess.run([os.environ['NATIVE_BINARY'], 'resume', run['run_id'],
        '--state', str(root/'state'), '--prompt-file', str(prompt_file)], capture_output=True, text=True)
    assert resumed.returncode == 0, resumed.stderr + (pathlib.Path(record["cwd"]).parent / "native.log").read_text()
    fixed = service.result(run['run_id'])
    assert fixed['status'] == 'completed' and fixed['final_head'] != record['final_head'], fixed
    for field in ('run_id', 'session_id', 'cwd', 'tool_path', 'review_dir'):
        assert fixed[field] == record[field], (field, fixed)
    assert fixed['review']['head'] == fixed['final_head'], fixed
    assert fixed['review']['run_id'] != record['review']['run_id'], fixed
    assert fixed['resume_from']['head'] == record['final_head'], fixed
    assert_checked_head(fixed)
    assert fixed['review_test_status'] == 'reported', fixed
    ledger = pathlib.Path(fixed['cwd']).parent/'ledger.jsonl'
    rows = [json.loads(line) for line in ledger.read_text().splitlines()]
    assert len(rows) == 2 and rows[0]['tokens'] == rows[1]['tokens'] == 1234, rows
    assert not pathlib.Path(record['cwd']).is_relative_to(pathlib.Path(card['repo'])), record
    assert subprocess.check_output(['git','-C',card['repo'],'status','--porcelain'], text=True) == ''
    subprocess.run(['git','-C',card['repo'],'branch','local-only'], check=True)
    for ref, exit_code in [('refs/heads/local-only', 0), ('refs/heads/absent', 5)]:
        card['base_ref'] = ref
        with patch('plangraph.fleet_snapshot._projection_binary', return_value=os.environ['NATIVE_BINARY']), patch.object(seat_spawn, 'resources', return_value=(0, 50000)):
            other = await admitted_spawn(service, dict(card=card, prompt='brief marker'))
            await service.tasks[other['run_id']]
        record = service.result(other['run_id'])
        assert record['exit_code'] == exit_code, record
        assert exit_code == 0 or ref in record['reason'], record
    card['base_ref'] = 'refs/heads/main'
    with patch('plangraph.fleet_snapshot._projection_binary', return_value=os.environ['NATIVE_BINARY']), patch.object(seat_spawn, 'resources', return_value=(0, 50000)):
        denied = await admitted_spawn(service, dict(card=card, prompt='brief marker sandbox error marker'))
        await service.tasks[denied['run_id']]
    denied = service.result(denied['run_id'])
    assert denied['status'] == 'refused' and denied['reason'].startswith('sandbox_unavailable:'), denied
    assert 'bwrap: setting up uid map: Permission denied' in denied['reason'], denied
    assert denied['manifest']['try_count'] == 1 and denied['review_rounds'] == 0, denied
    for marker, tries, status in [('kill marker', 2, 'completed'), ('fail marker', 3, 'failed'), ('missing marker', 2, 'completed'), ('reject marker', 1, 'failed'), ('quota marker', 1, 'failed')]:
        brief = 'brief marker ' + marker + ('\nWhy: fixture item\n# Run values\nNAME: fixture-batch\n' if marker == 'reject marker' else '')
        with patch('plangraph.fleet_snapshot._projection_binary', return_value=os.environ['NATIVE_BINARY']), (
             patch.object(seat_spawn, 'resources', return_value=(0, 50000))), (
             patch.object(overflow, 'local_writer_hardware', return_value=(8, 12288))):
            retried = await admitted_spawn(service, dict(card=card, prompt=brief))
            await service.tasks[retried['run_id']]
        final = service.result(retried['run_id'])
        assert final['status'] == status, final
        assert final['manifest']['try_count'] == tries, final
        assert final['manifest']['brief'] == brief + '\n\nTEST_AND_BUILD_HOST: ' + os.environ['PLANGRAPH_HOST_NAME'] + '\n\nPlan item: demo:FIXTURE\n', final
        assert final['manifest']['worktree'] == final['cwd'], final
        if marker == 'reject marker':
            assert final['exit_code'] == 3 and final['review']['verdict'] == 'REQUEST_CHANGES', final
            assert final['round_stop'] == 'high_file_churn' and final['review_rounds'] == 3, final
            assert final['resumes'] == 2 and final['session_id'] == 'fixture-session', final
            messages = final['steer_messages']
            assert len(messages) == 1 and messages[0]['message'] == 'drop the fixture scope', messages
            assert messages[0]['delivered_at'], messages
            denied = subprocess.run([os.environ['NATIVE_BINARY'], 'steer-local', final['run_id'],
                '--state', str(root/'state')], input='too late', text=True, capture_output=True)
            assert json.loads(denied.stdout)['error'] == 'native writer is finished', denied.stdout
        elif marker == 'quota marker':
            # A usage limit ends the run after that turn: no relaunch, booked, QUOTA status line.
            assert final['result'] == 'QUOTA' and final['exit_code'] == 11, final
            assert final['status_line'].startswith('QUOTA 20'), final
            assert final['quota_limited']['reset_epoch'] > time.time(), final
            assert final.get('quota_record_error') is None, final
            # The stop is booked in the leg state the route reads (the fixture's own state home).
            from plangraph.routing_support.leg_state import LegStateStore
            booked = LegStateStore(pathlib.Path(os.environ['XDG_STATE_HOME']) / 'plangraph' / 'leg-state.sqlite')
            assert booked.leg_status('gpt-6.2-sol', harness='codex')['state'] == 'limited', final
            assert final['final_head'] != final['base_sha'], final
        elif status == 'failed':
            assert final['result'] == 'BLOCKED' and final['exit_code'] == 9, final
        else:
            assert final['session_id'] == 'fixture-session', final
    for marker in ('client marker', 'late marker'):
        with patch('plangraph.fleet_snapshot._projection_binary', return_value=os.environ['NATIVE_BINARY']), patch.object(seat_spawn, 'resources', return_value=(0, 50000)):
            reviewed = await admitted_spawn(service, dict(card=card, prompt='brief marker ' + marker))
            if marker == 'late marker':
                waiting = service.result(reviewed['run_id'])
                review_dir = pathlib.Path(waiting['review_dir'])
                for _ in range(200):
                    receipts = list(review_dir.glob('late-review-*.json'))
                    if receipts: break
                    await asyncio.sleep(.05)
                assert len(receipts) == 1, receipts
                pending = receipts[0]
                receipt = json.loads(pending.read_text())
                head = receipt['head']
                assert head and pending.name.startswith(f'late-review-{head}-'), receipt
                assert receipt['expected_leg'] == 'claude-sonnet-5-5-high', receipt
                assert service.result(reviewed['run_id'])['status'] == 'running'
                run_file = root/'state'/'runs'/receipt['run_id']/'record.json'
                run = json.loads(run_file.read_text())
                run.update(status='completed', host='fixture-worker', head_sha=head, overflow_remote=True,
                           chosen_leg={'id':'claude-sonnet-5-5-high','harness':'claude','tool_mode':'tools'},
                           stdout_tail='FILES READ: writer.txt\nTESTS: cargo test -p fixture — 1 passed\nVERDICT: ACCEPT\n')
                updated = run_file.with_suffix('.tmp')
                updated.write_text(json.dumps(run))
                updated.replace(run_file)
                await asyncio.wait_for(service.tasks[reviewed['run_id']], timeout=75)
            else:
                await service.tasks[reviewed['run_id']]
        final = service.result(reviewed['run_id'])
        if marker == 'client marker':
            assert final['exit_code'] == 10 and final['reason'].endswith('FAIL client_missing /fixture/codex'), final
            assert final['review']['verdict'] == 'REQUEST_CHANGES', final
            assert final['review']['head'] != final['final_head'], final
            assert final['review']['host'] == 'fixture-worker' and final['review']['item_key'] == 'demo:FIXTURE', final
            assert 'HIGH writer.txt:1' in final['review']['text'], final
            assert final['review_rounds'] == 1 and final['resumes'] == 1, final
            assert final['session_id'] == 'fixture-session', final
            assert pathlib.Path(final['review']['path']).read_text() == final['review']['text'], final
        else:
            assert final['status'] == 'completed' and final['final_head'] == head, final
            assert final['review']['verdict'] == 'ACCEPT', final
            assert final['review']['run_id'] == receipt['run_id'], final
            artifact = pending.with_suffix('.txt')
            for _ in range(150):
                if artifact.is_file(): break
                await asyncio.sleep(.05)
            assert artifact.read_text() == (
                f'HEAD: {head}\nFILES READ: writer.txt\n'
                'TESTS: cargo test -p fixture — 1 passed\nVERDICT: ACCEPT\n')
    with patch('plangraph.fleet_snapshot._projection_binary', return_value=os.environ['NATIVE_BINARY']), patch.object(seat_spawn, 'resources', return_value=(0, 50000)):
        holding = await admitted_spawn(service, dict(card=card, prompt='brief marker hold marker'))
        holding = service.result(holding['run_id'])
        pidfile = pathlib.Path(holding['cwd'])/'hold.pid'
        for _ in range(500):
            if pidfile.exists(): break
            await asyncio.sleep(.01)
        assert pidfile.exists(), holding
        assert holding['cwd'] != record['cwd'], holding
        assert subprocess.check_output(['git','-C',card['repo'],'status','--porcelain'], text=True) == ''
        codex_pid, tool_pid = map(int, pidfile.read_text().split())
        try:
            service.tasks[holding['run_id']].cancel()
            await asyncio.gather(service.tasks[holding['run_id']], return_exceptions=True)
            for _ in range(100):
                stat = subprocess.run(['ps','-o','stat=','-p',str(tool_pid)], capture_output=True, text=True).stdout.strip()
                if not stat or stat.startswith('Z'): break
                await asyncio.sleep(.01)
            assert not stat or stat.startswith('Z'), 'native cancellation left Codex tools alive'
        finally:
            import signal
            try: os.killpg(codex_pid, signal.SIGKILL)
            except ProcessLookupError: pass
# Exercise admission with fixed local policy; installed host policy may queue or
# remotely place the run, neither of which has a local supervisor task.
if os.getenv('FIXTURE_SLICES_CLI'):
    check_slice_handoff()
else:
    with patch('asyncio.create_subprocess_exec', side_effect=different_supervisor_path), patch('plangraph.spawner.host_ready.disk_free_gb', return_value=10), patch.object(overflow, 'placement_policy', return_value=('fixture', False)), patch.object(overflow, 'local_limits', return_value=(2048, 3000)), patch('plangraph.spawner.host_ready.local_disk_admission', return_value=(None, None)):
        asyncio.run(check())
"#]).output().unwrap();
    assert!(
        out.status.success(),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if let Some(keeper) = keeper {
        keeper.verify();
    }
    if slices == Some(false) {
        slices_fixture::verify_file_keeper(&dir);
    }
    let mut completed = Vec::new();
    for entry in fs::read_dir(dir.join("state/runs")).unwrap() {
        let path = entry.unwrap().path().join("ledger.jsonl");
        if !path.exists() {
            continue;
        }
        let ledger = fs::read_to_string(path).unwrap();
        let row: serde_json::Value = serde_json::from_str(ledger.lines().next().unwrap()).unwrap();
        if row["exit_code"] == 0 {
            // One counted CLI execution per completed run logs 1,234.
            assert_eq!(row["tokens"], 1234);
            assert_eq!(row["review_rounds"], 1);
            assert!(row["wall_minutes"].as_f64().unwrap() > 0.0);
            completed.push(row["changed_lines"].as_u64().unwrap());
        }
    }
    // The plain, local-only-base and missing-marker runs commit writer.txt and
    // writer-path, one line each; the kill-marker relaunch also keeps the killed
    // attempt's partial.txt. The completed late review carries its marker line.
    completed.sort_unstable();
    let expected: &[u64] = if slices.is_some() {
        &[2, 2]
    } else if systemd_path {
        &[2]
    } else {
        &[2, 2, 2, 3, 3]
    };
    assert_eq!(completed, expected);
    fixture.close().unwrap();
}
