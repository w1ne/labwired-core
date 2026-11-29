#!/usr/bin/env python3
"""Exercise the actual smoke wrapper with controlled CLI/Cargo stand-ins."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

SMOKE = Path(__file__).resolve().parents[1] / "onboarding_smoke.sh"
CLI = """#!/usr/bin/env python3
import json, os, sys
from pathlib import Path
with open(os.environ["TRACE"], "a") as f:
    f.write("cli " + " ".join(sys.argv[1:]) + "\\n")
if sys.argv[1:] == ["--version"]:
    sys.exit(0)
assert sys.argv[1] == "test", sys.argv
out = Path(sys.argv[sys.argv.index("--output-dir") + 1])
out.mkdir(parents=True, exist_ok=True)
passed = os.environ.get("ASSERTION_FAIL") != "1"
(out / "result.json").write_text(json.dumps({
    "status": "pass", "instructions": 5, "stop_reason": "completed",
    "assertions": [{"passed": passed, "assertion": {"kind": "controlled"}}],
}))
"""
CARGO = """#!/usr/bin/env python3
import os, sys
with open(os.environ["TRACE"], "a") as f:
    f.write("cargo " + " ".join(sys.argv[1:]) + "\\n")
if sys.argv[1] == "build":
    sys.exit(0)
assert sys.argv[1] == "run" and "--" in sys.argv, sys.argv
os.execv(os.environ["FIXTURE_CLI"], [os.environ["FIXTURE_CLI"], *sys.argv[sys.argv.index("--") + 1:]])
"""


class SharedCLI(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name).resolve()
        subprocess.run(["git", "init", "-q", str(self.root)], check=True)
        subprocess.run(
            ["git", "-c", "user.name=CI", "-c", "user.email=ci@example.invalid",
             "commit", "-q", "--allow-empty", "-m", "fixture"],
            cwd=self.root, check=True,
        )
        self.commit = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=self.root, text=True).strip()
        self.bundle = self.root / "shared"
        self.bundle.mkdir()
        self.bin = self.root / "bin"
        self.bin.mkdir()
        for path, content in ((self.bundle / "labwired", CLI), (self.bin / "local-cli", CLI),
                              (self.bin / "cargo", CARGO)):
            path.write_text(content)
            path.chmod(0o755)
        self.digest = hashlib.sha256((self.bundle / "labwired").read_bytes()).hexdigest()
        for name, value in (("commit", self.commit), ("workspace", str(self.root)),
                            ("sha256", self.digest), ("run", "123:1")):
            (self.bundle / name).write_text(value + "\n")
        (self.root / "firmware.elf").write_bytes(b"fixture")
        (self.root / "smoke.yaml").write_text("inputs:\n  firmware: firmware.elf\n")
        self.trace = self.root / "trace"
        self.env = dict(os.environ, PATH=str(self.bin) + os.pathsep + os.environ["PATH"],
                        GITHUB_RUN_ID="123", GITHUB_RUN_ATTEMPT="1", GITHUB_SHA=self.commit,
                        TRACE=str(self.trace), FIXTURE_CLI=str(self.bin / "local-cli"))

    def run_smoke(self, *args, fail=False):
        result = subprocess.run(
            ["bash", str(SMOKE), "--target-id", "fixture", "--system", "system.yaml",
             "--script", "smoke.yaml", "--prebuilt-firmware", "firmware.elf",
             "--out-dir", "out", "--shared-cli-dir", str(self.bundle), *args],
            cwd=self.root, env=self.env, capture_output=True, text=True,
        )
        self.assertEqual(result.returncode, 1 if fail else 0, result.stdout + result.stderr)
        metrics = json.loads((self.root / "out/onboarding-metrics.json").read_text())
        return metrics, self.trace.read_text()

    def assert_source_fallback(self, *args):
        metrics, trace = self.run_smoke(*args)
        self.assertEqual(metrics["cli_source"], "source-build")
        self.assertIsNone(metrics["cli_artifact_sha256"])
        self.assertIn("cargo build -p labwired-cli", trace)
        self.assertIn("cargo run -q -p labwired-cli", trace)
        self.assertNotIn("cli --version", trace)
        self.assertTrue(metrics["smoke_passed"])
        self.assertIsNotNone(metrics["stages_ms"]["build_cli"])

    def test_exact_bundle_reuses_cli_and_preserves_simulation(self):
        metrics, trace = self.run_smoke()
        self.assertEqual(metrics["cli_source"], "shared-default")
        self.assertEqual(metrics["cli_artifact_sha256"], self.digest)
        self.assertIsNone(metrics["stages_ms"]["build_cli"])
        self.assertNotIn("cargo ", trace)
        self.assertIn("cli --version", trace)
        self.assertIn("cli test --script smoke.yaml", trace)
        self.assertTrue(metrics["smoke_passed"])
        self.assertEqual(metrics["boot_evidence"]["instructions"], 5)

    def test_bad_digest_falls_back(self):
        (self.bundle / "labwired").write_text(CLI + "\n# corrupted")
        self.assert_source_fallback()

    def test_wrong_commit_falls_back(self):
        (self.bundle / "commit").write_text("0" * 40 + "\n")
        self.assert_source_fallback()

    def test_wrong_attempt_falls_back(self):
        self.env["GITHUB_RUN_ATTEMPT"] = "2"
        self.assert_source_fallback()

    def test_wrong_workspace_falls_back(self):
        (self.bundle / "workspace").write_text("/different/checkout\n")
        self.assert_source_fallback()

    def test_missing_transfer_falls_back(self):
        (self.bundle / "labwired").unlink()
        self.assert_source_fallback()

    def test_feature_specific_build_never_reuses_default(self):
        self.assert_source_fallback("--cli-features", "native-test")

    def test_profile_specific_build_never_reuses_default(self):
        self.assert_source_fallback("--cli-profile", "native-system")

    def test_shared_cli_does_not_mask_failed_assertion(self):
        self.env["ASSERTION_FAIL"] = "1"
        metrics, trace = self.run_smoke(fail=True)
        self.assertEqual(metrics["cli_source"], "shared-default")
        self.assertEqual(metrics["failure_stage"], "run_smoke")
        self.assertFalse(metrics["smoke_passed"])
        self.assertIn("cli test", trace)


if __name__ == "__main__":
    unittest.main(verbosity=2)
