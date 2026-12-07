"""RT-P1-REVIEW round-3 fixes: risk tags and actions input."""
import pytest

from plangraph.review import actions, family


# 3 risk tags -----------------------------------------------------------
@pytest.mark.parametrize("tag", ["High-Risk", "live step", "live_step", " AUTH ", "money-transfer",
                                 "Public Release", "critical", "secrets"])
def test_high_risk_normalised(tag):
    assert family.is_high_risk(tag)
    assert len(family.families_for_risk(tag, "anthropic")) == 2


@pytest.mark.parametrize("tag", ["docs", "standard", "", None])
def test_standard_not_high(tag):
    assert not family.is_high_risk(tag)
    assert len(family.families_for_risk(tag, "anthropic")) == 1


# 4 actions -------------------------------------------------------------
def test_bare_string_files_is_one_file():
    got = actions.plan_actions({"verdict": "fix", "findings": [{"finding": "x", "files": "a/b.py"}]}, "P")
    assert got["fix_cards"][0]["files"] == ["a/b.py"]
    got = actions.plan_actions({"verdict": "fix", "findings": ["x"], "files": "c.py"}, "P")
    assert got["fix_cards"][0]["files"] == ["c.py"]


def test_non_dict_finding_wrapped_not_crash():
    got = actions.plan_actions({"verdict": "fix", "findings": [42, None, ["a"], {"finding": "ok"}]}, "P")
    cards = got["fix_cards"]
    assert len(cards) == 4 and cards[0]["finding"] == "42" and cards[3]["finding"] == "ok"
