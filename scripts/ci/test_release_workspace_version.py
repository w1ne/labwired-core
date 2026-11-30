#!/usr/bin/env python3
import importlib.util
import subprocess
import tempfile
import unittest
from pathlib import Path

MODULE = Path(__file__).with_name("check-release-workspace-version.py")
SPEC = importlib.util.spec_from_file_location("check_release_workspace_version", MODULE)
check = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(check)


class VersionContract(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        subprocess.run(["git", "init", "-q", str(self.root)], check=True)
        self.notes = self.root / "docs/releases/v0.27.0.md"
        self.notes.parent.mkdir(parents=True)

    def workspace(self, version):
        # A misleading package version elsewhere in the file is not accepted
        # as the workspace version.
        (self.root / "Cargo.toml").write_text(
            '[package]\nversion = "0.26.0"\n[workspace.package]\n'
            f'version = "{version}"\n'
        )

    def track_notes(self, text):
        self.notes.write_text(text)
        subprocess.run(["git", "add", str(self.notes)], cwd=self.root, check=True)

    def test_published_version(self):
        self.workspace("0.26.0")
        self.assertEqual(check.check_workspace(self.root, "v0.26.0"), "0.26.0")

    def test_new_candidate_with_tracked_notes(self):
        self.workspace("0.27.0")
        self.track_notes("# Release v0.27.0: New hardware\n")
        self.assertEqual(check.check_workspace(self.root, "v0.26.0"), "0.27.0")

    def test_older_workspace_fails(self):
        self.workspace("0.25.0")
        with self.assertRaisesRegex(ValueError, "older"):
            check.check_workspace(self.root, "v0.26.0")

    def test_malformed_version_fails(self):
        self.workspace("0.27")
        with self.assertRaisesRegex(ValueError, "Invalid release version"):
            check.check_workspace(self.root, "v0.26.0")

    def test_untracked_or_missing_notes_fail(self):
        self.workspace("0.27.0")
        with self.assertRaisesRegex(ValueError, "not tracked"):
            check.check_workspace(self.root, "v0.26.0")
        self.notes.write_text("# Release v0.27.0: New hardware\n")
        with self.assertRaisesRegex(ValueError, "not tracked"):
            check.check_workspace(self.root, "v0.26.0")

    def test_wrong_version_heading_fails(self):
        self.workspace("0.27.0")
        self.track_notes("# Release v0.28.0: Wrong version\n")
        with self.assertRaisesRegex(ValueError, "must start"):
            check.check_workspace(self.root, "v0.26.0")

    def test_blank_heading_fails(self):
        self.workspace("0.27.0")
        self.track_notes("# Release v0.27.0:   \n")
        with self.assertRaisesRegex(ValueError, "must start"):
            check.check_workspace(self.root, "v0.26.0")

    def test_invalid_public_pin_fails(self):
        self.workspace("0.26.0")
        with self.assertRaisesRegex(ValueError, "version tag"):
            check.check_workspace(self.root, "latest")


if __name__ == "__main__":
    unittest.main(verbosity=2)
