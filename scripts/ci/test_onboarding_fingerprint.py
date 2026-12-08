#!/usr/bin/env python3
"""Descriptor closure, fingerprint and drift basis for the onboarding scoreboard."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import generate_onboarding_scoreboard as scoreboard  # noqa: E402
from onboarding_fingerprint import descriptor_fingerprint  # noqa: E402


def write(root: Path, rel: str, text: str) -> None:
    path = root / rel
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


class Closure(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        write(self.root, "configs/systems/s.yaml", "chip: ../chips/c.yaml\n")
        write(
            self.root,
            "configs/chips/c.yaml",
            "include:\n  - base.yaml\n  - \"extra.yaml\"  # note\n"
            "peripherals:\n  - id: sim\n    path: ../peripherals/sim.yaml\n"
            "source:\n  path: vendor/sim.c\n",
        )
        write(self.root, "configs/chips/base.yaml", "include: [flow_a.yaml, 'flow_b.yaml']\n")
        for name in ("extra", "flow_a", "flow_b"):
            write(self.root, f"configs/chips/{name}.yaml", f"name: {name}\n")
        write(self.root, "configs/peripherals/sim.yaml", "registers: []\n")

    def tearDown(self):
        self.tmp.cleanup()

    def test_closure_follows_block_and_flow_includes_and_peripheral_paths(self):
        files = descriptor_fingerprint("configs/systems/s.yaml", self.root)["files"]
        self.assertEqual(
            files,
            sorted(
                f"configs/{rel}.yaml"
                for rel in (
                    "systems/s",
                    "chips/c",
                    "chips/base",
                    "chips/extra",
                    "chips/flow_a",
                    "chips/flow_b",
                    "peripherals/sim",
                )
            ),
        )

    def test_peripheral_edit_changes_the_digest(self):
        before = descriptor_fingerprint("configs/systems/s.yaml", self.root)["sha256"]
        write(self.root, "configs/peripherals/sim.yaml", "registers: [ctrl]\n")
        after = descriptor_fingerprint("configs/systems/s.yaml", self.root)["sha256"]
        self.assertNotEqual(before, after)

    def test_bare_chip_id_resolves_to_the_registry_file(self):
        write(self.root, "configs/systems/b.yaml", "chip: c\n")
        files = descriptor_fingerprint("configs/systems/b.yaml", self.root)["files"]
        self.assertIn("configs/chips/c.yaml", files)

    def test_missing_include_records_no_fingerprint(self):
        (self.root / "configs/chips/extra.yaml").unlink()
        self.assertIsNone(descriptor_fingerprint("configs/systems/s.yaml", self.root))

    def test_system_without_chip_records_no_fingerprint(self):
        write(self.root, "configs/systems/nochip.yaml", "name: nochip\n")
        self.assertIsNone(descriptor_fingerprint("configs/systems/nochip.yaml", self.root))

    def test_out_of_tree_system_records_no_fingerprint(self):
        # The chip resolves, so only the out-of-tree system path can fail here.
        outside = self.root.parent / f"{self.root.name}-outside.yaml"
        outside.write_text("name: outside\nchip: c\n", encoding="utf-8")
        try:
            self.assertIsNone(descriptor_fingerprint(outside, self.root))
        finally:
            outside.unlink()


class GitFallback(unittest.TestCase):
    def git(self, *args, date=None):
        env = dict(os.environ, GIT_AUTHOR_NAME="t", GIT_AUTHOR_EMAIL="t@t", GIT_COMMITTER_NAME="t",
                   GIT_COMMITTER_EMAIL="t@t")
        if date:
            env.update(GIT_AUTHOR_DATE=date, GIT_COMMITTER_DATE=date)
        subprocess.run(["git", "-C", str(self.root), *args], check=True, env=env, capture_output=True)

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.git("init", "-q", "-b", "main")
        write(self.root, "configs/systems/s.yaml", "chip: ../chips/c.yaml\n")
        write(self.root, "configs/chips/c.yaml", "name: c\n")
        self.git("add", ".")
        self.git("commit", "-q", "-m", "base", date="2026-12-01T00:00:00Z")
        self.saved = scoreboard.REPO_ROOT
        scoreboard.REPO_ROOT = self.root
        scoreboard._COMMIT_BEFORE_CACHE.clear()
        self.metric = {"status": "pass", "system": "configs/systems/s.yaml",
                       "started_at_utc": "2026-12-01T12:00:00Z"}

    def tearDown(self):
        scoreboard.REPO_ROOT = self.saved
        scoreboard._COMMIT_BEFORE_CACHE.clear()
        self.tmp.cleanup()

    def test_branch_edit_merged_after_the_run_reads_changed(self):
        # Authored before the run on a branch, merged into main after it.
        self.git("checkout", "-q", "-b", "edit")
        write(self.root, "configs/chips/c.yaml", "name: c2\n")
        self.git("commit", "-q", "-am", "edit", date="2026-12-01T10:00:00Z")
        self.git("checkout", "-q", "main")
        write(self.root, "README", "x\n")
        self.git("add", "README")
        self.git("commit", "-q", "-m", "other", date="2026-12-01T11:00:00Z")
        self.git("merge", "-q", "--no-ff", "edit", "-m", "merge", date="2026-12-01T14:00:00Z")
        self.assertEqual(scoreboard.descriptor_drift(self.metric), ("changed", "git"))

    def test_unchanged_tree_on_the_git_basis_is_unknown_not_unchanged(self):
        # A commit dated before the run can still have entered this history
        # afterwards, so an equal tree does not prove what the run saw.
        self.assertEqual(scoreboard.descriptor_drift(self.metric), ("unknown", "git"))

    def test_uncommitted_edit_reads_changed(self):
        write(self.root, "configs/chips/c.yaml", "name: dirty\n")
        self.assertEqual(scoreboard.descriptor_drift(self.metric), ("changed", "git"))

    def test_fast_forward_edit_after_the_run_is_unknown(self):
        # An --ff-only merge keeps the edit commit's pre-run author date.
        self.git("checkout", "-q", "-b", "ff")
        write(self.root, "configs/chips/c.yaml", "name: c2\n")
        self.git("commit", "-q", "-am", "edit", date="2026-12-01T10:00:00Z")
        self.git("checkout", "-q", "main")
        self.git("merge", "-q", "--ff-only", "ff")
        self.assertEqual(scoreboard.descriptor_drift(self.metric), ("unknown", "git"))

    def test_missing_git_history_reads_unknown(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write(root, "configs/systems/s.yaml", "chip: ../chips/c.yaml\n")
            write(root, "configs/chips/c.yaml", "name: c\n")
            saved = scoreboard.REPO_ROOT
            scoreboard.REPO_ROOT = root
            scoreboard._COMMIT_BEFORE_CACHE.clear()
            try:
                metric = {"status": "pass", "system": "configs/systems/s.yaml",
                          "started_at_utc": "2026-12-01T12:00:00Z"}
                self.assertEqual(scoreboard.descriptor_drift(metric), ("unknown", "none"))
            finally:
                scoreboard.REPO_ROOT = saved
                scoreboard._COMMIT_BEFORE_CACHE.clear()

    def test_recorded_sha256_takes_precedence(self):
        fingerprint = descriptor_fingerprint("configs/systems/s.yaml", self.root)
        metric = dict(self.metric, descriptor_fingerprint=fingerprint)
        self.assertEqual(scoreboard.descriptor_drift(metric), ("unchanged", "sha256"))
        write(self.root, "configs/chips/c.yaml", "name: edited\n")
        self.assertEqual(scoreboard.descriptor_drift(metric), ("changed", "sha256"))

    def test_digest_over_another_file_set_falls_back_to_git(self):
        # A fingerprint recorded by an older closure definition covers a
        # different set of files, so its digest cannot be compared.
        fingerprint = descriptor_fingerprint("configs/systems/s.yaml", self.root)
        older = dict(fingerprint, files=fingerprint["files"][:-1], sha256="0" * 64)
        metric = dict(self.metric, descriptor_fingerprint=older)
        self.assertEqual(scoreboard.descriptor_drift(metric), ("unknown", "git"))
        write(self.root, "configs/chips/c.yaml", "name: dirty\n")
        self.assertEqual(scoreboard.descriptor_drift(metric), ("changed", "git"))


if __name__ == "__main__":
    unittest.main()
