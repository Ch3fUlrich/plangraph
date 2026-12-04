# LE-CI-FLAKE-ENTRY-REPLAY-ENVIRONMENTS

- plan_source. Controller item `plangraph:LE-CI-FLAKE-ENTRY-REPLAY-ENVIRONMENTS`, plan-order-0847, SHA-256 `6e37137ab0587dcd558cb40084d76c549d25ca265b09f91154c5fefdcceaf63a` of its canonical JSON object (sorted keys, compact UTF-8). The digest requires five observations per environment, one-in-five red fixtures with both streams, and stable entry recovery.
- base commit. ed105212a98acee19c69b139adee767021a84e7a
- card SHA-256. 0179b0c345deefe922e329bc6a34b59bee96323f78743b56cefb9495599b4d8c
- tree SHA-256. 1e73a4f9e8381b71eec37961bded79a1e05cfb102349b4934c9ddf81a897f280
- evidence_after_deploy. On authorized Linux and native Windows part-entry hosts, record the exact compared commits and per-environment receipts for the unstable and stable fixtures. Confirm the Python readiness consumer's result with the required hosted CI result still present.

## Objective

Complete the isolated Postgres and native Windows part-entry paths for changed-test replay (`tools/merge_batch_plan.py::entry_replay`, `tools/ci_select.py::main`, `tools/merge_batch_build.py::part_readiness_problems`).

## Decision sources

- Reuse the base's existing replay policy. The Python batch builder uses the declared parent head for a stacked part and the fetched comparison head for an independent part, and replay records the fork point and exact head (`tools/merge_batch_build.py::cmd_build`, `tools/merge_batch_plan.py::replay_facts`).
- Postgres inventory uses the existing contract and exact file classification, including the exclusion for other files that name SQLite. Windows uses the workflow's native Rust steps and existing test-level platform selection (`.github/workflows/tests.yml:491`, `.github/workflows/tests.yml:767`, `tools/merge_batch_plan.py::_postgres_test`, `tools/merge_batch_plan.py::_rust_replay_inventory`).
- The base already supports `--replay --environment windows` on native Windows and Postgres replay with an explicit DSN. The missing paths are a throwaway cluster when no DSN is supplied, and combined Windows entry and replay. Currently `--run` calls the Linux command builder after replay (`tools/merge_batch_plan.py:749`, `tools/ci_select.py:446`, `tools/ci_select.py:684`).

## State and ownership

A Postgres replay owns one temporary socket-only cluster across collection and all five runs if the caller supplies no DSN. Reuse the optional pass's discovery, bootstrap and immediate shutdown, extracting its lifecycle to one context manager in `tools/pgtest.py`. The caller retains ownership of a supplied DSN. Detect an empty inventory before requiring a DSN or binaries. For nonempty inventory, absent dependencies or failed bootstrap make replay fail, with phase diagnostics in the existing evidence directory. Preserve the optional pass's existing skip contract. Stop any started cluster in cleanup on success, refusal or failure and remove its run-owned scratch. A hard interruption can leave run-owned scratch, isolated from later runs (`tools/pgtest.py::postgres_bin`, `tools/pgtest.py::run_keeper_postgres`, `tools/merge_batch_plan.py::_run_observation`, `tools/merge_batch_plan.py::entry_replay`).

Use the existing detached checkout and per-run evidence directory for Windows entry and replay. Run the ordinary native entry commands after the replay observations and return a failure if either work fails. The receipt stays specific to the five observations. A failed or interrupted replay cannot publish a successful latest receipt. Later runs create separate evidence directories and replace only their environment's latest receipt when observations finish (`tools/merge_batch_plan.py:762`, `tools/merge_batch_plan.py:787`, `tools/ci_select.py::_replay_problems`).

## Call paths

- On Linux `entry-set --replay --environment postgres` uses the existing Postgres inventory and environment, including `PG_KEEPER_BACKEND=postgres` for collection and every observation. Ordinary Linux entry remains available through `entry-set --run` (`tools/merge_batch_plan.py::replay_inventory`, `tools/merge_batch_plan.py::entry_replay`, `tools/ci_select.py::entry_commands`).
- On native Windows `entry-set --run --replay --environment windows` performs replay and runs the ordinary `rust-windows` commands in the exact head checkout. Read the exact head workflow with `windows_commands`. Use the existing affected Rust package list to select package commands when it is nonempty, or all Windows commands when the plan requires Windows with an empty package list. If the plan does not require Windows, omit ordinary Windows commands. With no applicable changed tests still run required ordinary Windows entry. Use the existing replay-only form for receipt repair (`tools/ci_select.py::entry_set`, `tools/merge_batch_plan.py::windows_commands`, `.github/workflows/tests.yml:767`).
- The readiness join continues to consume phase evidence through `tools/merge_batch_build.py::part_readiness_problems` and `tools/ci_select.py::ready_problems`. A mixed outcome emits `FLAKY` with its environment and a reference to evidence holding both streams.

## Reuse

Keep the existing inventory, observers, receipt layout, timeout handling and readiness validator. Use the existing Windows command reader. Move the CLI execution block in `tools/ci_select.py:663` to `tools/merge_batch.py` through the existing lazy tool loader, keeping the parser and standalone selector in `tools/ci_select.py`. The moved block owns Windows command execution. Pass native execution into `entry_replay` as an optional callback receiving the checked-out path and replay child environment. Keep its exit status separate from the saved replay receipt. Relocate `tools/merge_batch_plan.py::_run_observation` into the existing bounded-test module `tools/pgtest.py` with its timeout and stream handling intact. Keep both currently 800-line files within their card budgets (`tools/check_file_size.py:47`). Share Postgres cluster ownership with the optional pass and keep that pass's file selection independent (`tools/merge_batch_plan.py::windows_commands`, `tools/merge_batch_plan.py::_observe_python`, `tools/merge_batch_plan.py::_observe_rust`, `tools/pgtest.py::keeper_postgres_files`, `tools/pgtest.py::run_test_process`, `tools/merge_batch.py::main`).

## Tests

- `test_postgres_entry_replay_owns_cluster_without_dsn` calls the real `tools/ci_select.py::main` entry point against a Postgres-classified checkout with no inherited DSN. Use a deterministic third-run failure in a fixture that connects to the cluster. Assert five observations, ten distinct logs, a closed cluster, refusal through `ready_problems` even with hosted checks green, and stable success on retry with the first logs preserved. The base refuses before observation without a DSN. Require a real throwaway cluster on the provisioned Linux host.
- `test_postgres_empty_inventory_needs_no_cluster` calls the same CLI without a DSN for a commit with no Postgres inventory. It exits zero and writes no receipt. The base refuses even for an empty inventory.
- `test_native_windows_entry_runs_replay_and_native_commands` calls the combined CLI on native Windows with a Windows-only Rust fixture and a changed Python test whose execution would fail the fixture. Make the Rust replay fail only on its third observation. Assert five observations and both streams, ordinary Windows commands still run, the Linux commands are absent, and readiness refuses with `FLAKY (windows)`. A clean rerun passes. The base follows its Linux command builder after replay (`tools/ci_select.py:690`).
- `test_native_windows_empty_replay_runs_required_entry` calls the combined CLI against an implementation-only selected Rust change. It runs the applicable Windows commands with no replay receipt. The base follows the Linux path. Reuse the existing Windows fixture scaffold in `tests/test_ci_select_entry.py::test_native_windows_replay_records_five_observations` and the shared Linux batch fixture `tests/merge_batch_env.py::env_fixture`. `tests/test_merge_batch_part_entry.py::test_stacked_readiness_uses_its_parent_receipt` is the stacked regression test, which uses that helper via its module's `env`. Review r1 R3 applied.

## Non-goals

Scope is the documented Python batch entry path. Hosted workflow, active-train adoption, remote transport and the receipt format are outside the write set (`docs/ci-gate.md:123`, `docs/ci-gate.md:143`, `docs/ci-gate.md:150`).

## Acceptance

- Run `check_cmd` independently on provisioned Linux and native Windows. The protected `replay-required` block invokes the exact two new node IDs for the local host and, on Linux, the stacked and optional Postgres regressions in its fixed list. It requires a successful pytest process and one passed JUnit row per selected case. A missing, skipped, deselected, or unsuccessful case fails the command. Missing Postgres binaries, driver, or native Cargo must fail the required host cases. Review r1 R1 applied.
- Run `heldout_check` on both hosts. The protected `replay-heldout` block builds its own committed fixture tree and invokes the real `tools/ci_select.py::main` and `tools/merge_batch_build.py::part_readiness_problems` without importing the writable test file. It fails unless the unstable run reports a third-run failure, blocks READY even with hosted checks green, and saves five observations and both streams for all five attempts. The same head must pass on retry with earlier evidence preserved and still refuse a red hosted attempt. The Linux branch also checks temporary cluster cleanup. The Windows branch checks that the exact ordinary native entry command runs after replay. The pinned base fails the Linux path before replay without a DSN and the Windows stable path when it falls through to the Linux command builder (`tools/merge_batch_plan.py:749`, `tools/ci_select.py:684`). Review r1 R2 applied.
- Keep the two host command results and their exact implementation head in the acceptance receipt. The controller digest and key are in the header. Review r1 R4 applied.

### Protected host coverage command

```python replay-required
import os
import subprocess
import sys
import tempfile
import xml.etree.ElementTree as ET
from pathlib import Path

HOST_NODES = {
    "linux": (
        "test_postgres_entry_replay_owns_cluster_without_dsn",
        "test_postgres_empty_inventory_needs_no_cluster",
    ),
    "win32": (
        "test_native_windows_entry_runs_replay_and_native_commands",
        "test_native_windows_empty_replay_runs_required_entry",
    ),
}
LINUX_REGRESSIONS = (
    "tests/test_merge_batch_part_entry.py::test_stacked_readiness_uses_its_parent_receipt",
    "tests/test_affected_tests_keeper_postgres.py::test_optional_postgres_run_skips_without_psycopg",
    "tests/test_affected_tests_keeper_postgres.py::test_an_existing_pg_dsn_is_used_without_starting_a_cluster",
)

def require(ok, message):
    if not ok:
        raise SystemExit(message)

require(sys.platform in HOST_NODES, "expected a Linux or native Windows host")
nodes = [f"tests/test_ci_select_entry.py::{case}" for case in HOST_NODES[sys.platform]]
if sys.platform == "linux":
    nodes.extend(LINUX_REGRESSIONS)
env = dict(os.environ)
for name in ("PYTEST_ADDOPTS", "PYTEST_SHARD", "PYTHONOPTIMIZE"):
    env.pop(name, None)
for name in list(env):
    if name.startswith("PYTEST_QUARANTINE_"):
        env.pop(name)
with tempfile.TemporaryDirectory(prefix="entry-check-") as tmp:
    result = Path(tmp) / "result.xml"
    process = subprocess.run([sys.executable, "-m", "pytest", "-q", *nodes, "--junitxml", str(result)], env=env)
    require(process.returncode == 0 and result.is_file(), "required entry tests failed or produced no report")
    cases = ET.parse(result).findall(".//testcase")
    require(sorted(case.get("name") for case in cases) == sorted(node.split("::")[1] for node in nodes)
            and all(not any(case.find(tag) is not None for tag in ("skipped", "failure", "error")) for case in cases),
            "a required entry test was missing, skipped, or unsuccessful")
print(f"{sys.platform} entry coverage: {len(nodes)} required tests passed with zero skips")
```

### Protected independent replay check

```python replay-heldout
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

TOOLS = Path.cwd() / "tools"
sys.path.insert(0, str(TOOLS))
import merge_batch_build as build


def require(ok, message):
    if not ok:
        raise SystemExit(message)


def run(root, env, *command, timeout=120):
    return subprocess.run(command, cwd=root, env=env, capture_output=True, text=True, timeout=timeout)


def git(root, env, *args):
    process = run(root, env, "git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", *args)
    require(process.returncode == 0, f"fixture Git failed: {args[0]}")
    return process.stdout.strip()


def put(root, name, content):
    path = root / name
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content, encoding="utf-8")


def entry(root, env, base, head, environment, combined=False):
    args = [sys.executable, str(TOOLS / "ci_select.py"), "entry-set", "--root", str(root),
            "--base", base, "--head", head, "--replay", "--environment", environment]
    return run(root, env, *args, *(["--run"] if combined else []), timeout=240)


def readiness(root, base, head, changed, succeeded=True):
    prior = Path.cwd()
    try:
        os.chdir(root)
        return build.part_readiness_problems(
            "example/repo", {1: {"head": head, "files": [changed], "truncated": False, "labels": []}},
            [1], {1: base},
            attempts_for=lambda *args: [{"run_id": 1, "attempt": 1,
                                        "conclusion": "success" if succeeded else "failure"}],
        )
    finally:
        os.chdir(prior)


def check_receipt(directory, environment, base, head, node, expected):
    receipt = json.loads((directory / f"{environment}.json").read_bytes())
    require((receipt["base"], receipt["head"], receipt["environment"]) == (base, head, environment),
            "receipt identifies another base, head, or environment")
    require(receipt["runs"] == 5 and receipt["observations"] == {node: expected}
            and receipt["ok"] is ("fail" not in expected), "incorrect replay observations")
    require(receipt["flaky"] == ([node] if "fail" in expected else []), "incorrect flake list")
    logs = [directory / attempt[stream] for attempt in receipt["attempts"] for stream in ("stdout", "stderr")]
    require(len(logs) == len(set(logs)) == 10 and all(path.is_file() for path in logs),
            "both streams must be kept for all five attempts")
    record = directory / receipt["record"]
    require(record.is_file() and json.loads(record.read_bytes()) == receipt, "historical receipt missing")
    return {path: path.read_bytes() for path in [record, *logs]}


PG_TEST = """import os
from pathlib import Path

def test_probe():
    if os.environ.get("PG_KEEPER_BACKEND") != "postgres":
        return
    import psycopg
    from psycopg.conninfo import conninfo_to_dict
    dsn = os.environ["PG_DSN"]
    with psycopg.connect(dsn, connect_timeout=2) as connection:
        assert connection.execute("select 1").fetchone() == (1,)
    socket_dir = conninfo_to_dict(dsn)["host"]
    assert Path(socket_dir).is_absolute()
    Path(os.environ["ENTRY_SOCKET"]).write_text(socket_dir)
    counter = Path(os.environ["ENTRY_COUNT"])
    prior = int(counter.read_text()) if counter.exists() else 0
    counter.write_text(str(prior + 1))
    assert prior != 2
"""
RUST_LIB = """#[cfg(test)]
mod tests {
    #[test]
    fn native_entry() {
        let path = std::env::var("ENTRY_COUNT").unwrap();
        let count = std::fs::read_to_string(path).unwrap().parse::<u32>().unwrap();
        assert!(count >= 5);
        std::fs::write(std::env::var("ENTRY_MARKER").unwrap(), "native entry").unwrap();
    }
    #[test]
    fn wrong_ordinary_selection() {
        panic!("only the Windows workflow command may run");
    }
}
"""
RUST_TEST = """#![cfg(windows)]
#[test]
fn probe() {
    let path = std::env::var("ENTRY_COUNT").unwrap();
    let prior = std::fs::read_to_string(&path).ok()
        .and_then(|value| value.parse::<u32>().ok()).unwrap_or(0);
    std::fs::write(path, (prior + 1).to_string()).unwrap();
    assert_ne!(prior, 2);
}
"""


def fixture(tmp, env, host):
    root = tmp / "repo"
    root.mkdir()
    git(root, env, "init", "-q", "-b", "main")
    if host == "windows":
        put(root, "rust/Cargo.toml", '[workspace]\nmembers = ["pg-spawnd"]\nresolver = "2"\n')
        put(root, "rust/pg-spawnd/Cargo.toml", '[package]\nname = "pg-spawnd"\nversion = "0.1.0"\nedition = "2021"\n')
        put(root, "rust/pg-spawnd/src/lib.rs", RUST_LIB)
        put(root, ".github/workflows/tests.yml",
            "jobs:\n  rust-windows:\n    steps:\n"
            "      - run: cargo test -p pg-spawnd --lib tests::native_entry -- --exact\n")
    else:
        put(root, "README.md", "part entry fixture\n")
    git(root, env, "add", ".")
    git(root, env, "commit", "-qm", "base")
    base = git(root, env, "rev-parse", "HEAD")
    if host == "windows":
        changed = "rust/pg-spawnd/tests/probe.rs"
        node = f"{changed}::probe"
        put(root, changed, RUST_TEST)
    else:
        changed = "tests/contract/test_probe.py"
        node = f"{changed}::test_probe"
        put(root, changed, PG_TEST)
    git(root, env, "add", ".")
    git(root, env, "commit", "-qm", "changed test")
    return root, base, git(root, env, "rev-parse", "HEAD"), changed, node


def verify(tmp, host):
    count, marker, socket = (tmp / name for name in ("count", "marker", "socket"))
    for flag in ("PG_DSN", "PG_KEEPER_BACKEND", "PYTEST_ADDOPTS", "PYTEST_SHARD", "PYTHONOPTIMIZE"):
        os.environ.pop(flag, None)
    os.environ["PLANGRAPH_TELEMETRY_DIR"] = str(tmp / "telemetry")
    env = dict(os.environ, ENTRY_COUNT=str(count), ENTRY_MARKER=str(marker), ENTRY_SOCKET=str(socket),
               CARGO_TARGET_DIR=str(tmp / "target"), CARGO_NET_OFFLINE="true")
    root, base, head, changed, node = fixture(tmp, env, host)
    combined = host == "windows"
    if host == "postgres":
        result = entry(root, env, base, head, "default")
        require(result.returncode == 0, "default fixture replay failed")
    directory = tmp / "telemetry" / "entry-replay" / head
    red = entry(root, env, base, head, host, combined)
    require(red.returncode != 0 and f"FLAKY ({host}): {node}" in red.stderr, "the unstable fixture did not refuse")
    before = check_receipt(directory, host, base, head, node, ["pass", "pass", "fail", "pass", "pass"])
    require(any(f"FLAKY ({host}): {node}" in row for row in readiness(root, base, head, changed)),
            "the builder accepted a flaky receipt")
    if combined:
        require(marker.read_text() == "native entry", "ordinary Windows entry did not run after the replay")
        marker.unlink()
    else:
        require(not Path(socket.read_text()).exists(), "the failed replay left its cluster scratch")
    green = entry(root, env, base, head, host, combined)
    require(green.returncode == 0 and not readiness(root, base, head, changed),
            "the stable fixture did not clear entry and readiness")
    after = check_receipt(directory, host, base, head, node, ["pass"] * 5)
    require(before.keys().isdisjoint(after) and all(path.read_bytes() == data for path, data in before.items()),
            "the successful retry changed historical evidence")
    require(readiness(root, base, head, changed, False), "replay made a red hosted attempt pass")
    if combined:
        require(marker.read_text() == "native entry", "native entry success was not observed")
    else:
        require(not Path(socket.read_text()).exists(), "the stable replay left its cluster scratch")


require(sys.platform in {"linux", "win32"} and shutil.which("git"), "requires Linux or native Windows with Git")
host = "windows" if sys.platform == "win32" else "postgres"
if host == "windows":
    require(shutil.which("cargo"), "native Windows Cargo is required")
with tempfile.TemporaryDirectory(prefix="entry-heldout-") as directory:
    verify(Path(directory), host)
print(f"{host} held-out entry coverage passed")
```
