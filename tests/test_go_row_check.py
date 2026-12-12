"""One GO-row parser: the keeper's. The fixture table is shared with every other reader of a GO row."""
import json
import re
import subprocess
import sys
from pathlib import Path

import pytest

from plangraph.keeper import cli
from plangraph.keeper.store_runs import go_row_check

ROOT = Path(__file__).resolve().parent.parent
HEAD = "a" * 40
TABLE = json.loads((ROOT / "tests/fixtures/go_row_prefixes.json").read_text())["rows"]


def _case(entry):
    return entry["row"].replace("{head}", HEAD)


@pytest.mark.parametrize("entry", TABLE, ids=[e["name"] for e in TABLE])
def test_the_fixture_table_gives_the_keepers_verdict(entry):
    ok, reason = go_row_check(_case(entry))
    assert ok is entry["accept"], reason
    if not entry["accept"]:
        assert reason.startswith(entry["reason"] + ":")
        assert entry.get("token", "") in reason


@pytest.mark.parametrize("entry", TABLE, ids=[e["name"] for e in TABLE])
def test_the_cli_gives_the_same_verdict(entry, capsys):
    rc = cli.main(["go-row", "check", "--row", _case(entry)])
    out = capsys.readouterr().out.strip()
    assert (rc, out.split(":")[0]) == ((0, "accept") if entry["accept"] else (2, "refuse"))
    if not entry["accept"]:
        assert entry["reason"] in out and entry.get("token", "") in out


def test_the_cli_reads_the_row_from_stdin(monkeypatch, capsys):
    import io
    monkeypatch.setattr(sys, "stdin", io.StringIO("(18:30Z) GO #12\n"))
    assert cli.main(["go-row", "check"]) == 0
    assert capsys.readouterr().out.startswith("accept")


def test_no_second_go_prefix_pattern_in_this_repository():
    """The time-prefix grammar lives in store_waiver.GO_PREFIX only (LE-GO-ROW-PREFIX-PARSERS-DISAGREE)."""
    tracked = subprocess.run(["git", "ls-files", "src", "tools", "rust", "skills"], cwd=ROOT,
                             capture_output=True, text=True, check=True).stdout.split()
    hits = []
    for name in tracked:
        path = ROOT / name
        if path.suffix not in {".py", ".rs", ".sh", ".mjs", ".js", ""} or not path.is_file():
            continue
        for number, line in enumerate(path.read_text(errors="replace").splitlines(), 1):
            if re.search(r"\[0-5\]\[0-9x\]Z|\[0-9x\]Z|, date -u\)\?", line):
                hits.append(f"{name}:{number}")
    assert {h.split(":")[0] for h in hits} == {"src/plangraph/keeper/store_waiver.py"}, hits


def _git(root, *args):
    return subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@example.invalid", *args],
                          cwd=root, capture_output=True, text=True, check=True).stdout.strip()


@pytest.fixture
def train_repo(tmp_path):
    """main, then a train branch with three trailered keys: a resolver commit, a part, a checkpoint doc."""
    root = tmp_path / "repo"
    root.mkdir()
    _git(root, "init", "-q", "-b", "main")
    (root / "README.md").write_text("x\n")
    _git(root, "add", "-A")
    _git(root, "commit", "-q", "-m", "base\n\nPlan-Item: plangraph:ALREADY-LANDED")
    _git(root, "checkout", "-q", "-b", "train")
    (root / "src.txt").write_text("part\n")
    _git(root, "add", "-A")
    _git(root, "commit", "-q", "-m", "part\n\nPlan-Item: plangraph:PART-KEY")
    (root / "fix.txt").write_text("resolver\n")
    _git(root, "add", "-A")
    _git(root, "commit", "-q", "-m", "resolver slice\n\nPlan-Item: plangraph:RESOLVER-KEY")
    (root / "docs/checkpoints").mkdir(parents=True)
    (root / "docs/checkpoints/cp.md").write_text("deferred: LATER-KEY\n")
    _git(root, "add", "-A")
    _git(root, "commit", "-q", "-m", "checkpoint\n\nPlan-Item: plangraph:LATER-KEY")
    return root


def _row(keys, plan="plangraph:BATCH"):
    return (f"(10:00Z, date -u) GO #1 GO-HEAD {HEAD}; GO-KEYS [{','.join(keys)}]; "
            f"PLAN {plan} conforms=yes deviations=none")


def test_train_keys_come_from_the_trailers_with_checkpoint_only_keys_deferred(train_repo):
    from plangraph.keeper.evidence_git import GitAdapter
    from plangraph.keeper.evidence_pr import train_trailer_keys
    assert train_trailer_keys(GitAdapter(), str(train_repo), "train", ["main"]) == (
        ["plangraph:PART-KEY", "plangraph:RESOLVER-KEY"], ["plangraph:LATER-KEY"])


@pytest.mark.parametrize("qualified", [True, False])
def test_go_row_check_reports_unpaired_legacy_trailers(train_repo, capsys, qualified):
    """A qualified twin replaces its bare trailer, and a lone bare trailer names its commit."""
    message = "legacy part\n\nPlan-Item: LEGACY"
    if qualified:
        message += "\nPlan-Item: plangraph:LEGACY"
    _git(train_repo, "commit", "-q", "--allow-empty", "-m", message)
    commit = _git(train_repo, "rev-parse", "HEAD")
    row = _row(["plangraph:LEGACY", "plangraph:PART-KEY", "plangraph:RESOLVER-KEY"])
    rc = cli.main(["go-row", "check", "--repo", str(train_repo), "--head", "train",
                   "--exclude", "main", "--row", row])
    output = capsys.readouterr().out
    if qualified:
        assert (rc, output) == (0, "accept\n")
    else:
        assert rc == 2
        assert "go_row_train_unreadable" in output and "LEGACY" in output and commit in output


def test_a_key_only_drop_removes_both_legacy_trailer_twins(train_repo):
    """A legacy twin describes the same delivery when a later drop names its key."""
    _git(train_repo, "commit", "-q", "--allow-empty", "-m",
         "legacy part\n\nPlan-Item: LEGACY\nPlan-Item: plangraph:LEGACY")
    _git(train_repo, "commit", "-q", "--allow-empty", "-m",
         "Train 9: drop legacy part\n\nDropped-Part: plangraph:LEGACY")
    assert _train_keys(train_repo) == (
        ["plangraph:PART-KEY", "plangraph:RESOLVER-KEY"], ["plangraph:LATER-KEY"])


def test_a_row_must_name_exactly_the_delivered_trailered_keys(train_repo, capsys):
    delivered = ["plangraph:PART-KEY", "plangraph:RESOLVER-KEY"]
    argv = lambda keys: ["go-row", "check", "--repo", str(train_repo), "--head", "train",
                         "--exclude", "main", "--row", _row(keys)]
    assert cli.main(argv(delivered + ["plangraph:BATCH"])) == 0
    assert capsys.readouterr().out.startswith("accept")
    assert cli.main(argv(["plangraph:PART-KEY", "plangraph:BATCH"])) == 2
    assert "go_row_keys_missing" in (out := capsys.readouterr().out) and "plangraph:RESOLVER-KEY" in out
    assert cli.main(argv(delivered + ["plangraph:LATER-KEY"])) == 2
    assert "deferred" in (out := capsys.readouterr().out) and "plangraph:LATER-KEY" in out
    assert cli.main(argv(delivered + ["plangraph:NEVER-SHIPPED"])) == 2
    assert "no trailered commit" in (out := capsys.readouterr().out) and "plangraph:NEVER-SHIPPED" in out
    assert cli.main(["go-row", "check", "--repo", str(train_repo), "--head", "train", "--exclude",
                     "main", "--row", f"(10:00Z) GO #1 GO-HEAD {HEAD}"]) == 2
    assert "go_row_keys_missing" in capsys.readouterr().out
    assert cli.main(["go-row", "check", "--repo", str(train_repo), "--head", "nope", "--row", "GO"]) == 2
    assert "go_row_train_unreadable" in capsys.readouterr().out


@pytest.mark.parametrize("bare", ["PART-KEY", "LATER-KEY", "ORPHAN"])
def test_go_row_normalizes_only_bare_trailers_with_a_live_qualified_twin(train_repo, capsys, bare):
    """A later legacy trailer inherits neither delivery nor qualification on its own."""
    (train_repo / "legacy.txt").write_text("legacy\n")
    _git(train_repo, "add", "-A")
    _git(train_repo, "commit", "-qm", f"legacy\n\nPlan-Item: {bare}")
    sha = _git(train_repo, "rev-parse", "HEAD")
    row = _row(["plangraph:PART-KEY", "plangraph:RESOLVER-KEY", "plangraph:BATCH"])
    rc = cli.main(["go-row", "check", "--repo", str(train_repo), "--head", "train",
                   "--exclude", "main", "--row", row])
    out = capsys.readouterr().out
    if bare == "ORPHAN":
        assert rc == 2 and bare in out and sha in out
    else:
        assert rc == 0 and out == "accept\n"


def _part(root, key, name, text="x\n"):
    _git(root, "checkout", "-q", "-b", name, "train")
    (root / f"{name}.txt").write_text(text)
    _git(root, "add", "-A")
    _git(root, "commit", "-q", "-m", f"{name}\n\nPlan-Item: {key}")
    _git(root, "checkout", "-q", "train")
    _git(root, "merge", "-q", "--no-ff", "-m", f"Train 9: merge {name}", name)


@pytest.fixture
def dropped_repo(train_repo):
    """The train of ``train_repo`` plus a part merge that a revert with Dropped-Part cancels."""
    root = train_repo
    _part(root, "plangraph:DROPPED-KEY", "dropme")
    merge = _git(root, "rev-parse", "HEAD")
    _git(root, "revert", "-m", "1", "--no-edit", merge)
    _git(root, "commit", "-q", "--amend", "-m",
         f"Train 9: drop dropme\n\nThis reverts commit {merge[:12]}.\n\nDropped-Part: plangraph:DROPPED-KEY")
    return root


def _train_keys(root):
    from plangraph.keeper.evidence_git import GitAdapter
    from plangraph.keeper.evidence_pr import train_trailer_keys
    return train_trailer_keys(GitAdapter(), str(root), "train", ["main"])


def test_a_key_only_drop_cancels_a_commit_with_both_trailer_spellings(train_repo):
    """A redundant bare trailer on the dropped commit supplies no independent delivery."""
    _git(train_repo, "commit", "--allow-empty", "-qm",
         "deliver\n\nPlan-Item: DROP-ME\nPlan-Item: plangraph:DROP-ME")
    _git(train_repo, "commit", "--allow-empty", "-qm", "drop\n\nDropped-Part: plangraph:DROP-ME")
    assert _train_keys(train_repo) == (
        ["plangraph:PART-KEY", "plangraph:RESOLVER-KEY"], ["plangraph:LATER-KEY"])


def test_a_reverted_part_gives_up_its_keys(dropped_repo, capsys):
    assert _train_keys(dropped_repo) == (["plangraph:PART-KEY", "plangraph:RESOLVER-KEY"], ["plangraph:LATER-KEY"])
    row = _row(["plangraph:PART-KEY", "plangraph:RESOLVER-KEY", "plangraph:DROPPED-KEY"])
    assert cli.main(["go-row", "check", "--repo", str(dropped_repo), "--head", "train",
                     "--exclude", "main", "--row", row]) == 2
    assert "plangraph:DROPPED-KEY" in capsys.readouterr().out


def test_a_resolver_commit_after_the_drop_still_delivers_the_key(dropped_repo):
    (dropped_repo / "resolver2.txt").write_text("again\n")
    _git(dropped_repo, "add", "-A")
    _git(dropped_repo, "commit", "-q", "-m", "deliver it again\n\nPlan-Item: plangraph:DROPPED-KEY")
    assert "plangraph:DROPPED-KEY" in _train_keys(dropped_repo)[0]


def test_a_resolver_commit_outside_the_dropped_part_keeps_the_key(train_repo):
    root = train_repo
    (root / "outside.txt").write_text("resolver\n")
    _git(root, "add", "-A")
    _git(root, "commit", "-q", "-m", "outside the part\n\nPlan-Item: plangraph:DROPPED-KEY")
    _part(root, "plangraph:DROPPED-KEY", "dropme")
    merge = _git(root, "rev-parse", "HEAD")
    _git(root, "revert", "-m", "1", "--no-edit", merge)
    _git(root, "commit", "-q", "--amend", "-m",
         f"Train 9: drop dropme\n\nThis reverts commit {merge[:12]}.\n\nDropped-Part: plangraph:DROPPED-KEY")
    assert "plangraph:DROPPED-KEY" in _train_keys(root)[0]


def test_a_schema_raising_train_requires_matching_migration_field(train_repo, capsys):
    schema = train_repo / "src/plangraph/keeper/schema_pg.py"
    schema.parent.mkdir(parents=True, exist_ok=True)
    _git(train_repo, "checkout", "-q", "main")
    schema.write_text("MIGRATIONS = (Migration(1, 'a', X),)\n")
    _git(train_repo, "add", "-A")
    _git(train_repo, "commit", "-q", "-m", "v1\n\nPlan-Item: plangraph:BASE")
    _git(train_repo, "checkout", "-q", "train")
    schema.parent.mkdir(parents=True, exist_ok=True)
    schema.write_text("MIGRATIONS = (Migration(1, 'a', X), Migration(2, 'b', Y))\n")
    _git(train_repo, "add", "-A")
    _git(train_repo, "commit", "-q", "-m", "v2\n\nPlan-Item: plangraph:MIG")

    keys = ["plangraph:PART-KEY", "plangraph:RESOLVER-KEY", "plangraph:MIG"]
    base_row = _row(keys)
    assert cli.main(["go-row", "check", "--repo", str(train_repo), "--head", "train",
                     "--exclude", "main", "--row", base_row]) == 2
    out = capsys.readouterr().out
    assert "go_row_migration_missing" in out and "MIGRATION 2" in out

    bad_row = f"(10:00Z, date -u) GO #1 GO-HEAD {HEAD}; MIGRATION 1; GO-KEYS [{','.join(keys)}]; PLAN plangraph:BATCH conforms=yes deviations=none"
    assert cli.main(["go-row", "check", "--repo", str(train_repo), "--head", "train",
                     "--exclude", "main", "--row", bad_row]) == 2
    assert "go_row_migration_missing" in capsys.readouterr().out

    good_row = f"(10:00Z, date -u) GO #1 GO-HEAD {HEAD}; MIGRATION 2; GO-KEYS [{','.join(keys)}]; PLAN plangraph:BATCH conforms=yes deviations=none"
    assert cli.main(["go-row", "check", "--repo", str(train_repo), "--head", "train",
                     "--exclude", "main", "--row", good_row]) == 0
    assert capsys.readouterr().out.startswith("accept")

    assert cli.main(["go-row", "check", "--repo", str(train_repo), "--head", "train",
                     "--exclude", "0" * 40, "--row", good_row]) == 2
    assert "go_row_train_unreadable" in capsys.readouterr().out


def test_a_train_built_before_main_raised_the_schema_is_not_a_regression(train_repo, capsys):
    """main moved on to schema 2 after the train (schema 1) branched: the train raises nothing."""
    schema = train_repo / "src/plangraph/keeper/schema_pg.py"
    schema.parent.mkdir(parents=True, exist_ok=True)
    _git(train_repo, "checkout", "-q", "main")
    schema.write_text("MIGRATIONS = (Migration(1, 'a', X),)\n")
    _git(train_repo, "add", "-A")
    _git(train_repo, "commit", "-q", "-m", "v1\n\nPlan-Item: plangraph:BASE")
    _git(train_repo, "checkout", "-q", "-B", "stale")
    _git(train_repo, "checkout", "-q", "main")
    schema.write_text("MIGRATIONS = (Migration(1, 'a', X), Migration(2, 'b', Y))\n")
    _git(train_repo, "add", "-A")
    _git(train_repo, "commit", "-q", "-m", "v2\n\nPlan-Item: plangraph:MAINMOVE")
    from plangraph.keeper.evidence_git import GitAdapter
    from plangraph.keeper.evidence_pr import train_migration_rise
    assert train_migration_rise(GitAdapter(), str(train_repo), "stale", ["main"]) is None
    # a head that really lowered the schema below its merge base is still refused
    _git(train_repo, "checkout", "-q", "-B", "lowered", "main")
    schema.write_text("MIGRATIONS = (Migration(1, 'a', X),)\n")
    _git(train_repo, "add", "-A")
    _git(train_repo, "commit", "-q", "-m", "down\n\nPlan-Item: plangraph:DOWN")
    with pytest.raises(ValueError, match="regressed"):
        train_migration_rise(GitAdapter(), str(train_repo), "lowered", ["main"])
