"""apply.sh provider-node cases against a stand-in OmniRoute CLI and REST gateway.

Moved from AutoOS tests/linux/34-ai-services.sh with the OmniRoute setup (sha b778a652),
including the base_from_keys cases (OMNIROUTE-LOCAL-BASE-URL): a self-hosted endpoint is
never named in the public registry; apply.sh takes the node baseUrl from the git-ignored
keys file entry <key_name>_base_url and skips the provider when it is missing.
"""
import json
import subprocess
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[2]
HELPER = Path(__file__).with_name("_apply_node_sandbox.sh")


def sh(script: str) -> subprocess.CompletedProcess:
    return subprocess.run(
        ["bash", "-c", f'set -u; ROOT="{ROOT}"; . "{HELPER}"; {script}'],
        capture_output=True, text=True, timeout=300)


@pytest.fixture
def sandbox(tmp_path):
    made = sh("_node_sandbox")
    assert made.returncode == 0, made.stderr
    d = Path(made.stdout.strip().splitlines()[-1])
    yield d
    subprocess.run(["rm", "-rf", str(d)], check=False)


def apply(d: Path, *args: str) -> str:
    quoted = " ".join(f'"{a}"' for a in args)
    return sh(f'_node_apply "{d}" {quoted}').stdout


def test_builtin_provider_needs_no_node(sandbox):
    (sandbox / "keys.yml").write_text("free_ai: not-a-real-key-123\n")
    out = apply(sandbox)
    assert "  + free-ai registered" in out, out
    assert "providers add free-ai --credential-env AUTOOS_KEY_FREE_AI --yes" in (
        sandbox / "calls.log").read_text().splitlines()
    assert json.loads((sandbox / "nodes.json").read_text()) == []


def test_registry_api_base_creates_a_node(sandbox):
    (sandbox / "keys.yml").write_text("meta: not-a-real-key-123\n")
    out = apply(sandbox)
    assert "provider node created" in out, out
    assert "  + meta-api registered" in out, out
    body = json.loads((sandbox / "last_body.json").read_text())
    assert body["baseUrl"] == "https://api.meta.ai/v1"
    assert "fake-manage-key-MUSEREG" not in (sandbox / "argv.log").read_text()


def test_base_from_keys_takes_the_url_from_the_keys_file(sandbox):
    assert sh(f'_node_base_from_keys "{sandbox}"').returncode == 0
    (sandbox / "keys.yml").write_text(
        "meta: not-a-real-key-123\nmeta_base_url: https://models.example.test/v1\n")
    out = apply(sandbox)
    assert "provider node created" in out, out
    assert "  + meta-api registered" in out, out
    posts = [l for l in (sandbox / "curl.log").read_text().splitlines()
             if l.startswith("POST") and "/api/provider-nodes" in l]
    assert len(posts) == 1
    body = json.loads((sandbox / "last_body.json").read_text())
    assert body["baseUrl"] == "https://models.example.test/v1"
    assert "providers add meta_base_url" not in (sandbox / "calls.log").read_text()
    # No catalog sync for a self-hosted node: its models are the declared
    # custom-models.json rows only (operator 2026-12-10).
    assert "  = meta-api: self-hosted node, models come from custom-models.json (no sync)" in out, out
    assert "models meta-api" not in (sandbox / "calls.log").read_text()


def test_base_from_keys_without_url_is_skipped(sandbox):
    assert sh(f'_node_base_from_keys "{sandbox}"').returncode == 0
    (sandbox / "keys.yml").write_text("meta: not-a-real-key-123\n")
    out = apply(sandbox)
    assert "  - meta-api: base_from_keys, but no meta_base_url in api-keys.yml (skipped)" in out, out
    assert "provider node created" not in out
    assert "/api/provider-nodes" not in "".join(
        l for l in (sandbox / "curl.log").read_text().splitlines(True) if l.startswith("POST"))


def test_dry_run_plans_without_writing(sandbox):
    (sandbox / "keys.yml").write_text("meta: not-a-real-key-123\n")
    out = apply(sandbox, "--dry-run")
    assert "meta-api" in out, out
    assert "POST" not in (sandbox / "curl.log").read_text()
