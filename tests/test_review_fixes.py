"""W-F3 review fixes: keeper-shaped halt payload and byte-exact diff split (hermetic)."""
import inspect
import re
import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parent))
from test_review_predeploy import _diff  # noqa: E402

from plangraph.inbox import routes  # noqa: E402
from plangraph.review import actions, split  # noqa: E402

# R-1 --------------------------------------------------------------------


def test_halt_payload_matches_the_keeper_ask_contract():
    got = actions.plan_actions({"verdict": "halt", "reason": "scope", "risk_tags": ["auth"]},
                               "P3", key="demo:A")
    item = got["inbox"][0]
    found = re.findall(r'body\.get\("(\w+)"|_need\(body, "(\w+)"\)',
                       inspect.getsource(routes._ask))
    keys = {a or b for a, b in found}
    assert set(item) == {"key", "text", "default_answer", "deadline", "risk_tags"}
    assert set(item) <= keys
    assert keys - set(item) == {"workflow_id", "run_id", "attempt", "expected_state"}
    assert item["key"] == "demo:A" and item["default_answer"] is None
    assert item["deadline"] is None and item["risk_tags"] == ["auth"]


# R-3 --------------------------------------------------------------------

QUOTED = ('diff --git "a/docs/d\\303\\251 x.txt" "b/docs/d\\303\\251 x.txt"\n'
          '--- "a/docs/d\\303\\251 x.txt"\n+++ "b/docs/d\\303\\251 x.txt"\n@@ -1 +1 @@\n+q\n')
RENAME = ("diff --git a/old.py b/rust/worker/new.py\nsimilarity index 100%\n"
          "rename from old.py\nrename to rust/worker/new.py\n")
BINARY = ("diff --git a/docs/i.bin b/docs/i.bin\nindex 1..2 100644\n"
          "Binary files a/docs/i.bin and b/docs/i.bin differ\n")
UNICODE = _diff("docs/über.md", "ä \x0c line sep")
BIG = _diff("src/plangraph/big.py", "y" * 5000)
CHUNK = re.compile(r"(?m)^diff --git .*\n(?:(?!diff --git ).*\n)*")


@pytest.mark.parametrize("cap", [10, 300, 100_000])
def test_parts_reproduce_the_diff_byte_for_byte(cap):
    text = _diff("docs/a.md") + QUOTED + BINARY + UNICODE + RENAME + BIG
    parts = split.split_diff_by_module(text, cap)
    assert "".join(p.text for p in parts) == text
    assert sum(p.size for p in parts) == len(text.encode("utf-8"))


def test_interleaved_modules_lose_nothing():
    text = _diff("docs/a.md") + RENAME + _diff("docs/b.md") + BIG
    joined = "".join(p.text for p in split.split_diff_by_module(text, 100_000))
    assert sorted(CHUNK.findall(joined)) == sorted(CHUNK.findall(text))
    assert len(joined) == len(text)


def test_quoted_and_non_ascii_paths_are_parsed():
    parts = split.split_diff_by_module(QUOTED + UNICODE + RENAME, 100_000)
    files = split.file_part_map(parts)
    assert "docs/dé x.txt" in files and "docs/über.md" in files
    assert "rust/worker/new.py" in files
    assert "(unparsed)" not in files
    assert {p.module for p in parts} == {"docs", "rust/worker"}


def test_oversized_single_file_stays_alone_and_whole():
    parts = split.split_diff_by_module(BIG, 100)
    assert len(parts) == 1 and parts[0].text == BIG


def test_headerless_input_is_kept_whole():
    parts = split.split_diff_by_module("not a diff\n", 10)
    assert "".join(p.text for p in parts) == "not a diff\n"


# W-F4b round 2 ----------------------------------------------------------

from plangraph.review import family  # noqa: E402


@pytest.mark.parametrize("writer", [
    "anthropic/claude-sonnet-4-5", "Anthropic", "CLAUDE-OPUS", "openrouter/anthropic/claude-x",
    "claude-sonnet-4-5", " ANTHROPIC "])
def test_normalised_writer_family_is_never_returned(writer):
    assert "anthropic" not in family.families_for_risk("high", writer)
    assert all(leg.family != "anthropic" for leg in family.pick_legs(writer, need=2))


@pytest.mark.parametrize("writer,gone", [
    ("ovh/GPT-oss-120b", "openai"), ("OpenAI", "openai"), ("o3-mini", "openai"),
    ("opencode/deepseek-v3", "deepseek"), ("DeepSeek", "deepseek"),
    ("Qwen3.8-Flash", "alibaba"), ("qwen", "alibaba")])
def test_model_id_and_alias_writers_exclude_their_family(writer, gone):
    assert gone not in family.families_for_risk("high", writer)
    assert gone not in [leg.family for leg in family.pick_legs(writer, need=3)]
    assert len(family.families_for_risk("high", writer)) == 2


@pytest.mark.parametrize("writer", ["mystery-model", "", None, "  ", "gpt-claude-3", "unknwn"])
def test_unknown_writer_family_fails_closed_in_all_three(writer):
    """One shared check: no function treats an unresolvable writer as 'any family allowed'."""
    for call in (lambda: family.pick_legs(writer),
                 lambda: family.pick_legs(writer, need=2),
                 lambda: family.families_for_risk("high", writer),
                 lambda: family.families_for_risk("standard", writer),
                 lambda: family.check_cross_family(writer, "claude-opus-4"),
                 lambda: family.check_cross_family(writer, "gpt-oss-120b")):
        with pytest.raises(family.FamilyError, match="unknown writer family"):
            call()


def test_known_writer_forms_still_resolve():
    for writer, want in [("Anthropic", "anthropic"), ("ovh/gpt-oss-120b", "openai"),
                         ("xiaomi", "xiaomi"), ("mimo-v2", "xiaomi")]:
        assert family.writer_key(writer) == want


def test_halt_without_key_raises_and_other_words_do_not_need_one():
    for key in (None, ""):
        with pytest.raises(ValueError, match="key"):
            actions.plan_actions({"verdict": "halt", "reason": "x"}, "P1", key=key)
    assert actions.plan_actions({"verdict": "fix", "reason": "x"}, "P1")["fix_cards"]
    assert actions.plan_actions("pass", "P1")["pass"] is True


def test_rename_chunk_is_grouped_by_the_new_path_and_keeps_its_bytes():
    parts = split.split_diff_by_module(_diff("docs/a.md") + RENAME, 100_000)
    assert [p.module for p in parts] == ["docs", "rust/worker"]
    assert parts[1].files == ["rust/worker/new.py"] and parts[1].text == RENAME


def test_binary_chunk_is_its_own_file_and_splits_off_under_a_small_cap():
    text = _diff("docs/a.md") + BINARY
    parts = split.split_diff_by_module(text, len(_diff("docs/a.md").encode()))
    assert [p.files for p in parts] == [["docs/a.md"], ["docs/i.bin"]]
    assert parts[1].text == BINARY and "".join(p.text for p in parts) == text


def test_rename_and_binary_hunks_are_never_cut_by_a_tiny_cap():
    parts = split.split_diff_by_module(RENAME + BINARY, 1)
    assert [p.text for p in parts] == [RENAME, BINARY]
