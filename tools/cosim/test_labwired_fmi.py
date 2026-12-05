"""Regression for ambiguous FMI input bindings; no native FMU is executed."""
import hashlib
from pathlib import Path
import sys
import tempfile
from types import ModuleType, SimpleNamespace
import unittest
from unittest.mock import patch

from labwired_fmi import Bridge


class InputBindingTest(unittest.TestCase):
    def make_bridge(self, inputs, outputs):
        fmpy = ModuleType("fmpy")
        fmi2 = ModuleType("fmpy.fmi2")
        vars = [
            SimpleNamespace(name=name, causality=direction, type="Real", valueReference=ref)
            for name, direction, ref in [
                ("a", "input", 1), ("alias_a", "input", 1),
                ("b", "input", 2), ("y", "output", 3), ("alias_y", "output", 3),
            ]
        ]
        fmpy.read_model_description = lambda *a, **k: SimpleNamespace(
            fmiVersion="2.0", coSimulation=SimpleNamespace(modelIdentifier="test"),
            modelVariables=vars, guid="test",
        )
        fmpy.extract = lambda *a, **k: k["unzipdir"]
        fmi2.FMU2Slave = lambda **k: SimpleNamespace(
            instantiate=lambda: None, setupExperiment=lambda **k: None,
            enterInitializationMode=lambda: None,
        )
        with tempfile.TemporaryDirectory() as tmp:
            source = Path(tmp) / "source.fmu"
            source.write_bytes(b"synthetic description fixture")
            digest = hashlib.sha256(source.read_bytes()).hexdigest()
            with patch.dict(sys.modules, {"fmpy": fmpy, "fmpy.fmi2": fmi2}):
                return Bridge(source, digest, inputs, outputs, tmp)

    def test_conflicting_input_aliases_rejected(self):
        with self.assertRaisesRegex(ValueError, "duplicate input value reference"):
            self.make_bridge(["a", "alias_a"], ["y"])

    def test_distinct_inputs_and_output_aliases_preserved(self):
        bridge = self.make_bridge(["a", "b"], ["y", "alias_y"])
        self.assertEqual(bridge.input_refs, [1, 2])
        self.assertEqual(bridge.output_refs, [3, 3])


if __name__ == "__main__":
    unittest.main()
