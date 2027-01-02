import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import prune_merged_branches as prune


class ClassifyTests(unittest.TestCase):
    def verdict(self, name, sha, merged=None, open_heads=(), status=None):
        return prune.classify(
            prune.Branch(name, sha),
            merged or {},
            set(open_heads),
            lambda _sha: status or prune.PatchStatus(True, False, 1),
        )

    def test_open_pull_request_wins_over_merged_head(self):
        verdict = self.verdict("x", "a", merged={"x": "a"}, open_heads={"x"})
        self.assertEqual(verdict, "keep:open-pr")

    def test_merged_head_match_deletes(self):
        self.assertEqual(self.verdict("x", "a", merged={"x": "a"}), prune.MERGED)

    def test_merged_head_at_older_commit_does_not_delete(self):
        verdict = self.verdict("x", "new", merged={"x": "old"})
        self.assertEqual(verdict, "keep:unmerged")

    def test_tip_contained_in_base_deletes(self):
        status = prune.PatchStatus(has_commits=False, is_ancestor=True, new_patches=0)
        self.assertEqual(self.verdict("x", "a", status=status), prune.ANCESTOR)

    def test_patch_equivalent_deletes(self):
        status = prune.PatchStatus(has_commits=True, is_ancestor=False, new_patches=0)
        self.assertEqual(self.verdict("x", "a", status=status), prune.PATCH)

    def test_unique_patches_are_kept(self):
        status = prune.PatchStatus(has_commits=True, is_ancestor=False, new_patches=2)
        self.assertEqual(self.verdict("x", "a", status=status), "keep:unmerged")


class InspectTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.repo = Path(self.tmp.name)
        self.old_cwd = os.getcwd()
        os.chdir(self.repo)
        self.git("init", "-q", "-b", "main")
        self.git("config", "user.email", "test@example.invalid")
        self.git("config", "user.name", "Test")
        self.write("file", "one\n")
        self.a = self.commit("A")
        self.write("file", "two\n")
        self.b = self.commit("B")

    def tearDown(self):
        os.chdir(self.old_cwd)
        self.tmp.cleanup()

    def git(self, *args):
        return subprocess.run(
            ("git", "-C", str(self.repo)) + args, capture_output=True, text=True, check=True
        ).stdout

    def write(self, name, text):
        (self.repo / name).write_text(text)

    def commit(self, message):
        self.git("add", "-A")
        self.git("commit", "-q", "-m", message)
        return self.git("rev-parse", "HEAD").strip()

    def test_tip_at_base_has_no_commits(self):
        status = prune.inspect(self.b, self.b)
        self.assertFalse(status.has_commits)

    def test_new_commit_is_not_patch_equivalent(self):
        self.write("other", "new\n")
        tip = self.commit("C")
        status = prune.inspect(tip, self.b)
        self.assertTrue(status.has_commits)
        self.assertEqual(status.new_patches, 1)

    def test_replayed_commit_is_patch_equivalent(self):
        self.git("checkout", "-q", "-b", "replay", self.a)
        self.git("cherry-pick", "-n", self.b)
        self.git("commit", "-q", "-m", "B replayed")
        tip = self.git("rev-parse", "HEAD").strip()
        self.assertNotEqual(tip, self.b)
        status = prune.inspect(tip, self.b)
        self.assertTrue(status.has_commits)
        self.assertEqual(status.new_patches, 0)


if __name__ == "__main__":
    os.environ.setdefault("PYTHONDONTWRITEBYTECODE", "1")
    unittest.main()
