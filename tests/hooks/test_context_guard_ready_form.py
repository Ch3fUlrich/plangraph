"""ready runs `plangraph handoff-form check`: a refusal blocks ready, an old or missing plangraph does not."""
import os
import sys

import pytest

from test_context_guard_ready_v2 import make_ready_fixture

REASONS = "line 1 must be `# Handoff - role - session - time`"


def _stub_plangraph(tmp, code, out=REASONS):
    stub = tmp / "plangraph"
    stub.write_text(f"#!{sys.executable}\nimport sys\nassert sys.argv[1:3] == ['handoff-form', 'check']\n"
                    f"print({out!r})\nsys.exit({code})\n")
    stub.chmod(0o755)
    return stub


@pytest.fixture
def ready(tmp_path):
    handoff, card, checker, env, marker, run = make_ready_fixture(tmp_path)
    env.pop("AUTOOS_HANDOFF_FORM_CHECK")
    return handoff, marker, tmp_path, run


@pytest.mark.skipif(os.name == "nt", reason="the stub is a shebang script")
def test_refused_form_blocks_ready_and_prints_the_reasons(ready):
    handoff, marker, tmp, run = ready
    _stub_plangraph(tmp, 1)
    p = run("ready", str(handoff))
    assert p.returncode == 2 and REASONS in p.stderr and "handoff-form check refused ready" in p.stderr
    assert not marker.exists()


@pytest.mark.skipif(os.name == "nt", reason="the stub is a shebang script")
def test_good_form_lets_ready_through(ready):
    handoff, marker, tmp, run = ready
    _stub_plangraph(tmp, 0, "")
    assert run("ready", str(handoff)).returncode == 0
    assert marker.is_file()


@pytest.mark.skipif(os.name == "nt", reason="the stub is a shebang script")
def test_a_plangraph_without_the_subcommand_is_skipped(ready):
    handoff, marker, tmp, run = ready
    _stub_plangraph(tmp, 2)
    p = run("ready", str(handoff))
    assert (p.returncode, p.stderr) == (0, "") and marker.is_file()


def test_a_missing_plangraph_is_skipped(ready):
    handoff, marker, _, run = ready
    p = run("ready", str(handoff))
    assert (p.returncode, p.stderr) == (0, "") and marker.is_file()
