"""Run trusted FMI reference fixtures through the real native LabWired runner.

Usage:
    python check_fmi_reference.py --labwired /path/to/labwired \\
        --reference-zip /path/to/Reference-FMUs.zip --chip /path/to/chip.yaml

Requires FMPy==0.3.26 in the invoking Python environment. No network access
or install is performed by this test. The official v0.0.42 ZIP and the two
FMUs are pinned; no third-party model is checked into this repository.
"""
import argparse
import hashlib
import json
from pathlib import Path
import shlex
import subprocess
import sys
import tempfile
import zipfile

ARCHIVE = "b6b4a195b9c0f6bdd3459cd949cbb35fc21ee2049d6dab4cb7a3ba7da63b1e97"
MODELS = {
    "Dahlquist": "8f716dddc2fadef29e35d37e29586d5e607894b8a2adb4f16b4a78a1aca58e86",
    "Feedthrough": "97efc93d9317a4f313a7075aac199107416015dfe394407ff341030861914f96",
}
WORKER = Path(__file__).with_name("labwired_fmi.py").resolve()


def check(condition, message):
    if not condition:
        raise AssertionError(message)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--labwired", required=True, type=Path)
    parser.add_argument("--reference-zip", required=True, type=Path)
    parser.add_argument("--chip", required=True, type=Path)
    args = parser.parse_args()
    from fmpy import __version__
    check(__version__ == "0.3.26", f"unexpected FMPy version: {__version__}")
    check(hashlib.sha256(args.reference_zip.read_bytes()).hexdigest() == ARCHIVE, "archive hash mismatch")

    with tempfile.TemporaryDirectory(prefix="labwired-fmi-reference-") as directory:
        root = Path(directory)
        with zipfile.ZipFile(args.reference_zip) as archive:
            for model, sha in MODELS.items():
                data = archive.read(f"2.0/{model}.fmu")
                check(hashlib.sha256(data).hexdigest() == sha, f"{model} hash mismatch")
                (root / f"{model}.fmu").write_bytes(data)

        def worker(model, inputs, outputs, sha=None):
            command = [sys.executable, "-I", str(WORKER), str(root / f"{model}.fmu"),
                       "--sha256", sha or MODELS[model]]
            for flag, names in (("--input", inputs), ("--output", outputs)):
                for name in names:
                    command += [flag, name]
            return command

        def run_worker(command, frames, error=None):
            run = subprocess.run(command, input="".join(json.dumps(f) + "\n" for f in frames),
                                 text=True, capture_output=True, timeout=15)
            results = [json.loads(line) for line in run.stdout.splitlines()]
            if error is not None:
                check(run.returncode != 0 and error in results[-1].get("error", ""),
                      f"expected {error}, got {run.returncode}: {results} {run.stderr}")
            else:
                check(run.returncode == 0, f"worker failed: {results} {run.stderr}")
            return results

        u, y = "Float64_continuous_input", "Float64_continuous_output"
        feed = worker("Feedthrough", [u], [y])
        dahl = worker("Dahlquist", [], ["x"])
        frame = lambda t, dt, inputs: {"time_ns": t, "dt_ns": dt, "inputs": inputs}
        values = run_worker(dahl, [frame(0, 0, {}), frame(100000000, 100000000, {})])
        check(values == [{"outputs": {"x": 1.0}}, {"outputs": {"x": 0.9}}], "initialization or state advance")
        run_worker(worker("Dahlquist", [], ["x"], "0" * 64), [frame(0, 0, {})], "SHA-256 mismatch")
        run_worker(worker("Dahlquist", [], ["unknown"]), [frame(0, 0, {})], "Real output")
        run_worker(worker("Feedthrough", ["Boolean_input"], [y]), [frame(0, 0, {})], "Real input")
        run_worker(feed, [frame(0, 0, {})], "missing or unexpected")
        run_worker(feed, [frame(0, 0, {u: True})], "expected finite Real")
        run_worker(feed, [frame(10000000, 10000000, {u: 1}), frame(30000000, 10000000, {u: 1})], "non-contiguous")
        run_worker(feed, [frame(10000000, 10000000, {u: 1}), frame(30000000, 20000000, {u: 1})], "variable communication steps")
        print("PASS: initialization and seven invalid-input/contract refusals")

        def runner(model, command, inputs, outputs, step_ns, steps, seed=()):
            wrapper = root / (model + ".sh")
            wrapper.write_text("#!/bin/sh\nexec " + shlex.join(command) + "\n")
            wrapper.chmod(0o700)
            manifest = root / (model + ".yaml")
            # JSON is a valid YAML representation; exact strings and paths are preserved.
            manifest.write_text(json.dumps({
                "name": model, "chip": str(args.chip.resolve()), "external_devices": [],
                "cosim_models": [{"id": model, "adapter": "external_process",
                                  "model": "./" + wrapper.name, "step_ns": step_ns,
                                  "inputs": inputs, "outputs": outputs}],
            }))
            result = subprocess.run([str(args.labwired.resolve()), "cosim-step", str(manifest),
                                     "--steps", str(steps), "--json", *seed],
                                    capture_output=True, timeout=20)
            check(result.returncode == 0, result.stderr.decode() + result.stdout.decode())
            return result.stdout

        def decay():
            return runner("plant", dahl, {}, {"x": "plant.x"}, 100000000, 10)

        data = decay()
        check(data == decay(), "repeat run differs")
        states = [item["outputs"]["plant.x"] for item in json.loads(data)]
        check(len(states) == 10 and abs(states[-1] - 0.9**10) < 1e-12, "Dahlquist trajectory")
        print(f"PASS: 10 dynamic steps, final x={states[-1]}, repeat byte-identical")
        for value in (2.75, -3.0):
            data = runner("feed", feed, {u: "plant.u"}, {y: "plant.y"}, 10000000, 3,
                          ("--set", f"plant.u={value}"))
            states = [item["outputs"]["plant.y"] for item in json.loads(data)]
            check(states == [value] * 3, "feedthrough routing")
            print(f"PASS: input {value}, three outputs {states}")


if __name__ == "__main__":
    main()

