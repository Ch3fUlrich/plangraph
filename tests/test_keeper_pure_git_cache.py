"""Git answers about full object ids are cached; anything naming a ref never is."""
import subprocess

import pytest

from plangraph.keeper import context_sources as src

A, B, C = "a" * 40, "b" * 40, "c" * 40


class FakeGit:
    """Counts every subprocess call; answers like git for a tiny repo."""

    def __init__(self, repo, fail=None):
        self.repo, self.calls, self.fail = str(repo), [], fail

    def repo_path(self, project):
        return self.repo

    def repo_ref(self, project):
        return "origin/main"

    def _run(self, repo, args, **kwargs):
        self.calls.append(list(args))
        if self.fail:
            raise self.fail
        code, out = 0, ""
        if args[0] == "for-each-ref":
            out = f"refs/remotes/origin/main {A}\nrefs/heads/lane/k-1 {B}\n"
        elif args[0] == "rev-parse":
            out = A + "\n"
        elif args[0] == "remote":
            out = "origin\n" if len(args) == 1 else "local\n"
        elif args[0] == "merge-base":
            code = 1 if args[-2] == B else 128 if args[-2] == C else 0
        return subprocess.CompletedProcess(args, code, out, "")

    def count(self, name):
        return sum(call[0] == name for call in self.calls)


def ancestor(git, one, two):
    return src._git(git, git.repo, ["merge-base", "--is-ancestor", "--end-of-options", one, two])


def test_full_sha_ancestry_runs_git_once(tmp_path):
    git = FakeGit(tmp_path)
    assert ancestor(git, A, A) == ancestor(git, A, A) == (0, "")
    assert git.count("merge-base") == 1


def test_negative_ancestry_answer_is_cached(tmp_path):
    git = FakeGit(tmp_path)
    assert ancestor(git, B, A)[0] == ancestor(git, B, A)[0] == 1
    assert git.count("merge-base") == 1


def test_show_of_a_sha_is_cached(tmp_path):
    git = FakeGit(tmp_path)
    for _ in range(2):
        src._ok(git, git.repo, ["show", "-s", "--format=%P%x1f%s", "--end-of-options", A])
    assert git.count("show") == 1


def test_rev_list_of_a_sha_range_is_cached(tmp_path):
    git = FakeGit(tmp_path)
    for _ in range(2):
        src._ok(git, git.repo, ["rev-list", "--first-parent", "--merges", "--end-of-options", f"{A}..{B}"])
    assert git.count("rev-list") == 1


@pytest.mark.parametrize("args", [
    ["merge-base", "--is-ancestor", "--end-of-options", A, "origin/main"],
    ["merge-base", "--is-ancestor", "--end-of-options", "refs/heads/x", A],
    ["rev-list", "--first-parent", "--merges", "--end-of-options", f"{A}..origin/main"],
    ["rev-list", "--all", "--end-of-options", A],
    ["show", "-s", "--end-of-options", "HEAD"],
    ["rev-parse", "--verify", "--end-of-options", A],
])
def test_anything_naming_a_ref_runs_every_time(tmp_path, args):
    git = FakeGit(tmp_path)
    src._git(git, git.repo, args)
    src._git(git, git.repo, args)
    assert git.count(args[0]) == 2


def test_failed_and_timed_out_calls_are_not_cached(tmp_path):
    git = FakeGit(tmp_path)
    assert ancestor(git, C, A)[0] == ancestor(git, C, A)[0] == 128
    assert git.count("merge-base") == 2
    git = FakeGit(tmp_path, fail=subprocess.TimeoutExpired("git", 1))
    assert ancestor(git, A, A) == (None, None) and ancestor(git, A, A) == (None, None)
    assert git.count("merge-base") == 2
    git.fail = None
    assert ancestor(git, A, A) == (0, "") and ancestor(git, A, A) == (0, "")
    assert git.count("merge-base") == 3


def test_cache_is_bounded(tmp_path, monkeypatch):
    monkeypatch.setattr(src, "_PURE_CACHE_CAP", 2)
    git = FakeGit(tmp_path)
    for sha in ("1" * 40, "2" * 40, "3" * 40):
        ancestor(git, sha, A)
    assert len(git.__dict__["_context_pure_git"]) == 2


def test_open_lanes_asks_about_shas_and_answers_the_same(tmp_path, monkeypatch):
    cached, plain = FakeGit(tmp_path / "x"), FakeGit(tmp_path / "y")
    src._REFS.clear()
    first = src.open_lanes(cached, "demo", "demo:K-1", fresh=True)
    again = src.open_lanes(cached, "demo", "demo:K-1", fresh=True)
    monkeypatch.setattr(src, "_pure_cache", lambda git: None)
    off = [src.open_lanes(plain, "demo", "demo:K-1", fresh=True) for _ in range(2)]
    assert first == again == off[0] == off[1] == ["lane/k-1"]
    assert [c[-2:] for c in cached.calls if c[0] == "merge-base"] == [[B, A]]
    assert cached.count("merge-base") == 1       # the second call is answered from the cache
    assert plain.count("merge-base") == 2        # cache off: git every time
    assert cached.count("rev-parse") == 2        # the target ref is resolved once per refs snapshot
