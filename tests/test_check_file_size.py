#!/usr/bin/env python3
"""Drive the 1,000-line gate as a subprocess from real Git fixture repositories."""
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from test_hooks_prepush import HOOK  # a private fresh checkout: the host checkout's age must not decide these tests

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "tools" / "check_file_size.py"
ZERO = "0" * 40


def blob(n):
    """n lines of text — `splitlines()` counts n whatever the last newline does."""
    return "".join("x\n" for _ in range(n))


class RepoFixture(unittest.TestCase):
    """A temp git repo the checker is pointed at through its cwd."""

    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="check-file-size-"))
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        self.repo = self.tmp / "repo"
        self.repo.mkdir()
        self.git("init", "-q")
        # CI runners carry no git identity: a fixture commit must carry its own.
        self.git("config", "user.name", "file-size tests")
        self.git("config", "user.email", "filesize@example.invalid")

    def git(self, *args):
        return subprocess.run(["git"] + list(args), cwd=str(self.repo),
                              capture_output=True, text=True)

    def test_head_batches_binary_and_non_utf8_blobs(self):
        import importlib.util
        from unittest.mock import patch
        spec = importlib.util.spec_from_file_location("file_size", SCRIPT)
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        (self.repo / "binary.bin").write_bytes(b"\xff\0\n")
        (self.repo / "text.txt").write_bytes(b"\xff\nlast")
        self.git("add", ".")
        self.assertEqual(self.git("commit", "-qm", "fixture").returncode, 0)
        original = subprocess.run
        with patch.object(module.subprocess, "run", wraps=original) as run:
            self.assertEqual(module.measure(self.repo, set(), "HEAD"),
                             ({"text.txt": 2}, 1))
        self.assertEqual(len(run.call_args_list), 2)
        self.assertIn("--batch", run.call_args_list[-1].args[0])

    def test_capped_doc_over_its_cap_is_refused_naming_file_and_cap(self):
        self.file("docs/SPAWNER.md", 728)
        self.assertPasses(self.check())
        self.file("docs/SPAWNER.md", 729)
        run = self.check()
        self.assertFails(run, "docs/SPAWNER.md: 729 lines > doc cap 728")
        # The cap holds in HEAD mode, which the pre-push gate uses.
        self.commit("over")
        self.assertFails(self.check("--head", "HEAD"), "docs/SPAWNER.md: 729 lines > doc cap 728")

    def write(self, rel, text):
        path = self.repo / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")
        return path

    def file(self, rel, n):
        """An n-line file, staged — only tracked files are measured."""
        self.write(rel, blob(n))
        self.git("add", "--", rel)
        return self.repo / rel

    def commit(self, message):
        run = self.git("commit", "-q", "-m", message)
        self.assertEqual(run.returncode, 0, run.stderr)

    def baseline(self, text):
        self.write(".filesize-baseline", text)

    def baseline_map(self):
        out = {}
        text = (self.repo / ".filesize-baseline").read_text(encoding="utf-8")
        for line in text.splitlines():
            if line.strip():
                path, count = line.split()
                out[path] = int(count)
        return out

    def check(self, *args):
        env = os.environ.copy()
        env.pop("FILESIZE_REQUIRE_BASE", None)
        return subprocess.run([sys.executable, str(SCRIPT)] + list(args),
                              cwd=str(self.repo), capture_output=True, text=True,
                              env=env)

    def assertPasses(self, run):
        self.assertEqual(run.returncode, 0, "expected green:\n" + run.stdout + run.stderr)

    def assertFails(self, run, needle):
        out = run.stdout + run.stderr
        self.assertEqual(run.returncode, 1, "expected refusal, got %d:\n%s" % (run.returncode, out))
        self.assertIn(needle, out, "the refusal never named it:\n" + out)


def test_malformed_batch_header_refuses(tmp_path):
    subprocess.run(["git", "init", "-q", str(tmp_path)], check=True)
    subprocess.run(["git", "-C", str(tmp_path), "-c", "user.name=Test", "-c",
                    "user.email=test@example.invalid", "commit", "-qm", "initial",
                    "--allow-empty"], check=True)
    code = '''
import runpy
import subprocess
import sys
from unittest.mock import patch
original = subprocess.run
def run(argv, **kwargs):
    if "ls-tree" in argv and "-rz" in argv:
        return subprocess.CompletedProcess(argv, 0, b"100644 blob abc\\ttext.txt\\0")
    if "--batch" in argv:
        return subprocess.CompletedProcess(argv, 0, b"abc missing\\n")
    return original(argv, **kwargs)
sys.argv = [sys.argv[1], "--head", "HEAD"]
with patch.object(subprocess, "run", run):
    runpy.run_path(sys.argv[0], run_name="__main__")
'''
    result = subprocess.run([sys.executable, "-c", code, str(SCRIPT)],
                            cwd=tmp_path, capture_output=True, text=True)
    assert result.returncode == 1
    assert result.stdout == ""
    assert result.stderr == "check-file-size: malformed git cat-file --batch header\n"


class RequiredBaseTests(RepoFixture):
    """CI names its base: a checkout where it does not resolve must fail,
    not ratchet against HEAD (the change under test)."""

    def check_with_base(self, ref):
        env = dict(os.environ, FILESIZE_REQUIRE_BASE=ref)
        return subprocess.run([sys.executable, str(SCRIPT)], cwd=str(self.repo),
                              capture_output=True, text=True, env=env)

    def test_a_missing_required_base_fails(self):
        self.assertFails(self.check_with_base("origin/main"), "does not resolve")

    def test_a_required_base_behind_head_passes(self):
        self.file("small.py", 3)
        self.commit("small")
        self.git("update-ref", "refs/remotes/origin/main", "HEAD")
        self.file("other.py", 3)
        self.commit("other")
        self.assertPasses(self.check_with_base("origin/main"))

    def test_a_required_base_that_is_head_fails(self):
        """A push to main checks out the pushed tip as origin/main: naming it
        as the base would compare the change with itself."""
        self.file("small.py", 3)
        self.commit("small")
        self.git("update-ref", "refs/remotes/origin/main", "HEAD")
        self.assertFails(self.check_with_base("origin/main"), "HEAD itself")

    def test_the_required_base_is_the_only_reference(self):
        """On a push the base is the pushed-over sha, not origin/main (which
        then is the push itself): a baseline widened in the push fails."""
        self.file("big.py", 1050)
        self.baseline("big.py 1050\n")
        self.git("add", "--", ".filesize-baseline")
        self.commit("before")
        before = self.git("rev-parse", "HEAD").stdout.strip()
        self.file("big.py", 1060)
        self.baseline("big.py 1060\n")
        self.git("add", "--", ".filesize-baseline")
        self.commit("widen")
        self.git("update-ref", "refs/remotes/origin/main", "HEAD")
        self.assertPasses(self.check())  # origin/main == HEAD: blind
        self.assertFails(self.check_with_base(before), "big.py")

    def test_a_required_base_without_a_baseline_fails(self):
        """A base that resolves but carries no baseline must not turn the
        ratchet off while the tree carries one."""
        self.file("small.py", 3)
        self.commit("no baseline yet")
        before = self.git("rev-parse", "HEAD").stdout.strip()
        self.file("big.py", 1050)
        self.baseline("big.py 1050\n")
        self.git("add", "--", ".filesize-baseline")
        self.commit("baseline")
        self.assertFails(self.check_with_base(before), "carries no")


class LineLimitTests(RepoFixture):
    def test_a_new_1001_line_file_fails(self):
        self.file("big_module.py", 1001)
        self.assertFails(self.check(), "big_module.py")

    def test_a_1000_line_file_passes(self):
        self.file("edge_module.py", 1000)
        self.assertPasses(self.check())

    def test_documentation_uses_the_default_limit(self):
        # The base raised every tracked file, docs included, to 1,000 lines;
        # only DOC_CAPS names a tighter documentation cap.
        self.file("README.md", 900)
        self.file("docs/KEEPER.md", 1000)
        self.assertPasses(self.check())
        self.file("README.md", 1001)
        self.assertFails(self.check(), "README.md")

    def test_an_untracked_file_is_not_counted(self):
        self.write("loose_module.py", blob(901))  # never `git add`-ed
        self.assertPasses(self.check())

    def test_a_non_ascii_file_name_is_still_measured(self):
        # `git ls-files` quotes non-ASCII names (core.quotePath) and newline
        # splitting mangles them: the gate reads `ls-files -z` and splits on
        # NUL, or a file like this one is silently never measured.
        self.file("\u00fc.py", 1001)
        self.assertFails(self.check(), "\u00fc.py")


class BaselineTests(RepoFixture):
    def test_a_baseline_file_growing_fails(self):
        self.file("legacy.py", 1100)
        self.baseline("legacy.py 1100\n")
        self.assertPasses(self.check())
        self.file("legacy.py", 1110)
        self.assertFails(self.check(), "legacy.py")

    def test_a_baseline_file_shrinking_passes(self):
        self.file("legacy.py", 1090)
        self.baseline("legacy.py 1100\n")
        self.assertPasses(self.check())

    def test_the_baseline_document_may_shrink_but_never_grow(self):
        # The document is a ratchet, not a permission slip: a hand-raised count
        # or a hand-added entry is growth, and growth is refused wherever the
        # reference (origin/main, else HEAD) can be read.
        self.file("legacy.py", 1080)
        self.baseline("legacy.py 1100\n")
        self.git("add", "--", ".filesize-baseline")
        self.commit("grandfather legacy.py at 1100")
        self.baseline("legacy.py 1120\n")
        self.assertFails(self.check(), ".filesize-baseline")
        self.baseline("legacy.py 1090\n")
        self.assertPasses(self.check())
        self.baseline("legacy.py 1090\nother.py 1100\n")
        self.assertFails(self.check(), ".filesize-baseline")

    def test_a_malformed_baseline_is_refused(self):
        self.file("legacy.py", 1100)
        self.baseline("legacy.py not-a-count\n")
        self.assertFails(self.check(), ".filesize-baseline")


class UpdateBaselineTests(RepoFixture):
    def test_update_baseline_lowers_a_shrunk_count(self):
        self.file("legacy.py", 1100)
        self.baseline("legacy.py 1100\n")
        self.file("legacy.py", 1070)
        self.assertPasses(self.check("--update-baseline"))
        self.assertEqual(self.baseline_map(), {"legacy.py": 1070})

    def test_update_baseline_never_raises_a_grown_count(self):
        self.file("legacy.py", 1100)
        self.baseline("legacy.py 1100\n")
        self.file("legacy.py", 1120)
        self.assertFails(self.check("--update-baseline"), "legacy.py")
        self.assertEqual(self.baseline_map(), {"legacy.py": 1100})

    def test_update_baseline_never_adds_an_entry(self):
        self.file("legacy.py", 1100)
        self.baseline("legacy.py 1100\n")
        self.file("new_giant.py", 1050)
        self.assertFails(self.check("--update-baseline"), "new_giant.py")
        self.assertEqual(self.baseline_map(), {"legacy.py": 1100})

    def test_update_baseline_bootstraps_a_missing_baseline_once(self):
        # "generated once from today's tree": the first --update-baseline writes
        # the amnesty list for what is already over the line; everything after
        # it is the ratchet above. A file that never needed amnesty gets no entry.
        self.file("legacy.py", 1100)
        self.file("small.py", 200)
        self.assertPasses(self.check("--update-baseline"))
        self.assertEqual(self.baseline_map(), {"legacy.py": 1100})

    def test_update_baseline_refuses_a_baseline_that_would_grow(self):
        # --update-baseline must not launder a hand-grown baseline: the
        # baseline-vs-reference check (no entry added, none raised) runs BEFORE
        # the write, and a refusal writes nothing at all - not even a rewritten
        # copy that drops the comment the author left in the file.
        self.file("legacy.py", 1130)
        self.baseline("# grandfathered by hand\nlegacy.py 1100\n")
        self.git("add", "--", ".filesize-baseline")
        self.commit("grandfather legacy.py at 1100")
        path = self.repo / ".filesize-baseline"
        self.baseline("# raised by hand\nlegacy.py 1120\n")
        before = path.read_bytes()
        self.assertFails(self.check("--update-baseline"), "raised")
        self.assertEqual(path.read_bytes(), before)
        self.baseline("# entry added by hand\nlegacy.py 1100\nother.py 1100\n")
        before = path.read_bytes()
        self.assertFails(self.check("--update-baseline"), "added")
        self.assertEqual(path.read_bytes(), before)


class ExclusionTests(RepoFixture):
    def test_excluded_patterns_are_ignored(self):
        # `third_party/` beside `vendor/`: both vendor spellings are updated
        # wholesale, which the gate must never measure.
        for rel in ("a.lock", "data.json", "logo.svg", "app.min.js",
                    "vendor/vendored.py", "node_modules/dep.js",
                    "third_party/vendored.py"):
            self.file(rel, 1001)
        self.assertPasses(self.check())

    def test_an_allow_entry_with_a_reason_exempts_a_file(self):
        self.file("legacy_dump.py", 1001)
        self.write(".filesize-allow",
                   "legacy_dump.py kept verbatim: a recorded fixture dump\n")
        self.assertPasses(self.check())

    def test_an_allow_entry_without_a_reason_is_refused(self):
        self.file("legacy_dump.py", 1001)
        self.write(".filesize-allow", "legacy_dump.py\n")
        self.assertFails(self.check(), "reason")

    def test_binary_content_is_not_measured(self):
        # A NUL byte in the first 8 KiB marks binary content: a line count
        # over an image or a packed blob is not a source-size signal, so the
        # gate skips the file and says how many it skipped.
        self.write("payload_module.py", "\0" + blob(1001))
        self.git("add", "--", "payload_module.py")
        run = self.check()
        self.assertPasses(run)
        self.assertIn("1 binary file(s) skipped", run.stdout)
        self.write("payload_module.py", blob(1001))  # same shape, now text
        self.assertFails(self.check(), "payload_module.py")


class GateHookTests(RepoFixture):
    """Spec (3): the repo's pre-push hook (tools/hooks/pre-push) runs the
    checker on the pushing checkout and refuses the push on a violation."""

    def push(self):
        self.write("tools/check_file_size.py", "LIMIT = 1000\n")
        self.git("add", "--", "tools/check_file_size.py")
        self.git("commit", "-q", "-m", "fixture")
        head = self.git("rev-parse", "HEAD").stdout.strip()
        self.git("update-ref", "refs/remotes/origin/main", head)
        line = "refs/heads/lane %s refs/heads/lane %s\n" % (head, ZERO)
        env = os.environ.copy()
        env.pop("PREFLIGHT_SKIP", None)
        env.pop("FILESIZE_REQUIRE_BASE", None)
        return subprocess.run(
            [sys.executable, str(HOOK), "origin", "https://example.invalid/r.git"],
            cwd=str(self.repo), input=line, capture_output=True, text=True, env=env)

    def test_the_pre_push_hook_refuses_an_oversized_file(self):
        self.file("big_module.py", 1001)
        run = self.push()
        self.assertEqual(run.returncode, 1, run.stdout + run.stderr)
        self.assertIn("big_module.py", run.stdout + run.stderr)

    def test_the_pre_push_hook_passes_a_small_file(self):
        self.file("small_module.py", 1000)
        run = self.push()
        self.assertEqual(run.returncode, 0, run.stdout + run.stderr)

    def test_the_documented_install_runs_this_hook(self):
        """The tests above run HOOK; git runs <core.hooksPath>/pre-push. Pin
        that CONTRIBUTING's install points git at that same file, and that
        the file git runs carries the gate."""
        m = re.search(r"git config core\.hooksPath (\S+)",
                      (ROOT / "CONTRIBUTING.md").read_text(encoding="utf-8"))
        self.assertIsNotNone(m, "CONTRIBUTING.md lost the hook install line")
        self.assertEqual((ROOT / m.group(1) / "pre-push").resolve(),
                         (ROOT / "tools" / "hooks" / "pre-push").resolve())
        self.assertTrue(os.access(HOOK, os.X_OK), "pre-push not executable")
        self.assertIn("file_size_gate(local_sha)", HOOK.read_text(encoding="utf-8"))


class RealTreeTests(unittest.TestCase):
    def test_the_real_tree_passes(self):
        """The gate's own checkout passes its own gate — checked-in baseline
        entries cover today's giants, measured against the pushed-over commit."""
        probe = subprocess.run(["git", "rev-parse", "--show-toplevel"],
                               cwd=str(ROOT), capture_output=True, text=True)
        if probe.returncode != 0:
            self.skipTest("git cannot see this checkout (%s): a Windows-"
                          "created worktree read from WSL, not a checker "
                          "result" % probe.stderr.strip())
        env = os.environ.copy()
        if not env.get("FILESIZE_REQUIRE_BASE"):
            base = subprocess.run(["git", "rev-parse", "HEAD^"], cwd=str(ROOT),
                                  capture_output=True, text=True)
            self.assertEqual(base.returncode, 0, base.stderr)
            env["FILESIZE_REQUIRE_BASE"] = base.stdout.strip()
        run = subprocess.run([sys.executable, str(SCRIPT)], cwd=str(ROOT),
                             capture_output=True, text=True, env=env)
        self.assertEqual(run.returncode, 0,
                         "the checked-in tree must pass its own gate:\n"
                         + run.stdout + run.stderr)


if __name__ == "__main__":
    unittest.main(verbosity=2)
