#!/usr/bin/env python3
# LabWired - Firmware Simulation Platform
# SPDX-License-Identifier: MIT
"""Regression tests for the descriptor control runner's evidence handling."""

import contextlib
import io
import json
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import descriptor_negative_controls as controls


class NegativeControlsTest(unittest.TestCase):
    def test_exit_one_without_new_result_cannot_reuse_old_assertions(self):
        with tempfile.TemporaryDirectory(dir=controls.ROOT) as temp:
            root = Path(temp)
            chip = root / "chip.yaml"
            chip.write_text("value: original\n")
            firmware = root / "firmware.elf"
            firmware.write_bytes(b"fixture")
            script = root / "smoke.yaml"
            script.write_text(f'inputs:\n  firmware: "{firmware}"\n  system: "system.yaml"\n')
            spec = root / "controls.json"
            spec.write_text(json.dumps({
                "chip": str(chip), "script": str(script), "controls": [{
                    "name": "mutated", "replace": ["original", "mutated"],
                    "must_fail": "expected assertion",
                }],
            }))
            cli = root / "cli"
            cli.write_text('#!/bin/sh\ncase "$*" in *baseline*) exit 0;; *) exit 1;; esac\n')
            cli.chmod(0o755)
            out = root / "out"
            stale = out / "mutated" / "run" / "result.json"
            stale.parent.mkdir(parents=True)
            stale.write_text(json.dumps({"assertions": [
                {"passed": False, "assertion": "expected assertion"},
            ]}))
            argv = ["runner", "--cli", str(cli), "--controls", str(spec), "--out", str(out)]
            output = io.StringIO()
            with patch.object(sys, "argv", argv), contextlib.redirect_stdout(output):
                self.assertEqual(controls.main(), 1)
            self.assertFalse(stale.exists())
            self.assertIn("missing or invalid result.json", output.getvalue())


if __name__ == "__main__":
    unittest.main()
