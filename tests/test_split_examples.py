"""examples/: two clearly fictional projects, a batch, and a rendered page stay valid."""
import json
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "src"))
sys.path.insert(0, str(ROOT / "tools" / "split"))

import build_examples  # noqa: E402
import scrub_check as sc  # noqa: E402
from plangraph import views  # noqa: E402
from plangraph.keeper.importer import load_dir  # noqa: E402

EX = ROOT / "examples"


def test_two_fictional_projects_load():
    items = load_dir(EX / "plans")
    assert {i["project"] for i in items} == {"orchard", "lighthouse"}
    assert any(d.startswith("lighthouse:") for i in items for d in i["depends_on"])
    assert all("fictional" in (EX / "plans" / f"{p}.yaml").read_text()
               for p in ("orchard", "lighthouse"))


def test_snapshot_is_a_valid_graph_and_page_matches():
    snap = json.loads((EX / "snapshot.json").read_text())
    assert views.validate(snap["items"]) == []
    page = (EX / "rendered" / "demo.html").read_text()
    assert "orchard:O-3" in page and "<html" in page.lower()


def test_generated_files_are_up_to_date():
    assert build_examples.main(["--check"]) == 0


def test_batch_dry_runs_with_pinned_source(tmp_path):
    token = tmp_path / "tok"
    token.write_text("example-token\n")
    res = subprocess.run([sys.executable, str(ROOT / "tools" / "apply_batch.py"),
                          str(EX / "batch" / "demo-batch.yaml"), "--url", "http://127.0.0.1:1",
                          "--token-file", str(token), "--dry-run"],
                         capture_output=True, text=True, cwd=ROOT)
    assert res.returncode == 0, res.stdout + res.stderr
    assert "dry run: cancel 1, create 1, priority 1" in res.stdout


def test_examples_pass_scrub_check():
    assert sc.scan_tree(EX, sc.build_config()) == []


def test_readme_counts_and_pyproject_runtime_deps():
    import tomllib

    snap = json.loads((EX / "snapshot.json").read_text())
    items = snap["items"]
    projects = {item["project"] for item in items}
    readme = (ROOT / "README.md").read_text(encoding="utf-8")
    assert f"{len(projects)} projects" in readme
    assert f"{len(items)} items" in readme
    assert "254 items" not in readme

    packaging = tomllib.loads((ROOT / "pyproject.toml").read_text(encoding="utf-8"))
    deps = " ".join(packaging["project"].get("dependencies", []))
    for pkg in ("pyyaml", "cryptography", "jsonschema"):
        assert pkg in deps.lower(), pkg


def test_clean_machine_paths_capture_the_check_result():
    """Both walkthroughs execute the recorded check before attaching evidence."""
    readme = (ROOT / "README.md").read_text()
    workflow = (ROOT / ".github/workflows/tests.yml").read_text()
    clean_job = workflow.split("  readme-clean:", 1)[1].split("\n  pytest:", 1)[0]
    assert "[safe]" in clean_job and "directory = /src/.git" in clean_job
    assert 'GIT_CONFIG_GLOBAL="$CLONE_CONFIG" git clone --no-local /src /work' in clean_job
    for script in (readme, clean_job):
        assert "git init --quiet .keeper-demo/repo" in script
        captured = script.index('bash -c "$CHECK_COMMAND" || CHECK_EXIT=$?')
        evidence = script.index("evidence demo:LOCAL-1")
        assert captured < evidence
        assert '--command "$CHECK_COMMAND" --exit-code "$CHECK_EXIT"' in script[evidence:]
