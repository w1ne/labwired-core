"""Trusted-local FMI 2.0 Co-Simulation worker for LabWired JSONL.

The FMU owns the solver; LabWired owns integer nanosecond boundaries.
This first slice supports scalar Real inputs/outputs and fixed positive steps.
Native FMUs execute code: use only trusted, hash-pinned fixtures in local jobs.
This is NOT a sandbox, a browser adapter, or a full FMI importer.
"""
import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import sys
import tempfile


def number(value):
    if type(value) not in (int, float) or not math.isfinite(value):
        raise ValueError("expected finite Real")
    return float(value)


class Bridge:
    def __init__(self, path, sha256, inputs, outputs, directory):
        from fmpy import extract, read_model_description
        from fmpy.fmi2 import FMU2Slave

        source = Path(path)
        # Work with the exact bytes that were checked, not a mutable source path.
        with source.open("rb") as stream:
            data = stream.read(64 * 1024 * 1024 + 1)
        if len(data) > 64 * 1024 * 1024:
            raise ValueError("FMU exceeds trusted-local 64 MiB input limit")
        if hashlib.sha256(data).hexdigest() != sha256:
            raise ValueError("FMU SHA-256 mismatch")
        pinned = Path(directory) / "model.fmu"
        pinned.write_bytes(data)
        description = read_model_description(str(pinned), validate=True)
        if description.fmiVersion != "2.0" or description.coSimulation is None:
            raise ValueError("only FMI 2.0 Co-Simulation is supported")
        variables = {v.name: v for v in description.modelVariables}

        def refs(names, direction):
            if len(names) != len(set(names)):
                raise ValueError(f"duplicate {direction} variable")
            result = []
            for name in names:
                v = variables.get(name)
                if v is None or v.causality != direction or v.type != "Real":
                    raise ValueError(f"'{name}' must be an FMI Real {direction}")
                result.append(v.valueReference)
            # Two input aliases can write the same FMI storage location.
            # Reject ambiguous bindings before instantiation, not by write order.
            if direction == "input" and len(result) != len(set(result)):
                raise ValueError("duplicate input value reference")
            return result

        self.names = inputs
        self.outputs = outputs
        self.input_refs = refs(inputs, "input")
        self.output_refs = refs(outputs, "output")
        if not outputs:
            raise ValueError("at least one output required")
        unzip = extract(str(pinned), unzipdir=str(Path(directory) / "unpacked"))
        self.fmu = FMU2Slave(
            guid=description.guid,
            unzipDirectory=unzip,
            modelIdentifier=description.coSimulation.modelIdentifier,
            instanceName="labwired",
        )
        self.fmu.instantiate()
        self.fmu.setupExperiment(startTime=0.0)
        self.fmu.enterInitializationMode()
        self.initialized = False
        self.time_ns = 0
        self.step_ns = None

    def exchange(self, frame):
        t, dt, inputs = frame["time_ns"], frame["dt_ns"], frame["inputs"]
        if type(t) is not int or type(dt) is not int or not 0 <= t <= 2**53 - 1 or dt < 0:
            raise ValueError("invalid integer nanosecond boundary")
        if t - dt != self.time_ns or (dt == 0 and self.initialized):
            raise ValueError("non-contiguous or repeated initialization boundary")
        if self.step_ns is not None and dt != self.step_ns:
            raise ValueError("variable communication steps unsupported")
        if not isinstance(inputs, dict) or set(inputs) != set(self.names):
            raise ValueError("missing or unexpected FMU input variable")
        values = [number(inputs[name]) for name in self.names]
        if self.input_refs:
            self.fmu.setReal(self.input_refs, values)
        if not self.initialized:
            self.fmu.exitInitializationMode()
            self.initialized = True
        if dt:
            # FMPy's high-level doStep discards its returned status. Reject
            # warnings as well as errors rather than infer a successful step.
            status = self.fmu.fmi2DoStep(self.fmu.component, self.time_ns / 1e9, dt / 1e9, 1)
            if status != 0:
                raise ValueError(f"FMI doStep status {status}")
            self.step_ns = dt
        result = {
            name: number(value)
            for name, value in zip(self.outputs, self.fmu.getReal(self.output_refs), strict=True)
        }
        self.time_ns = t
        return result

    def close(self):
        try:
            if self.initialized:
                self.fmu.terminate()
        finally:
            self.fmu.freeInstance()


def serve(args, stdin, stdout):
    with tempfile.TemporaryDirectory(prefix="labwired-fmi-") as directory:
        bridge = None
        error = None
        try:
            bridge = Bridge(args.fmu, args.sha256, args.input, args.output, directory)
        except Exception as exc:
            error = str(exc)
        try:
            for line in stdin:
                try:
                    if error is not None:
                        raise ValueError(error)
                    response = {"outputs": bridge.exchange(json.loads(line))}
                    print(json.dumps(response, allow_nan=False), file=stdout, flush=True)
                except Exception as exc:
                    print(json.dumps({"error": str(exc)}), file=stdout, flush=True)
                    return 1
            return 0 if error is None else 1
        finally:
            if bridge is not None:
                bridge.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("fmu")
    parser.add_argument("--sha256", required=True)
    parser.add_argument("--input", action="append", default=[])
    parser.add_argument("--output", action="append", required=True)
    args = parser.parse_args()
    # Reserve the original pipe for protocol frames. Redirect native FMU and
    # FMPy stdout diagnostics to stderr, including C-level file descriptor 1.
    with os.fdopen(os.dup(sys.stdout.fileno()), "w") as protocol:
        os.dup2(sys.stderr.fileno(), sys.stdout.fileno())
        return serve(args, sys.stdin, protocol)


if __name__ == "__main__":
    sys.exit(main())

