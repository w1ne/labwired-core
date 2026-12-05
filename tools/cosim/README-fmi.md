# Trusted-local FMI reference experiment (V3)

This is the first interoperability slice, not production FMI support. Use the existing native external-process adapter and FMPy to execute a real FMI 2.0 Co-Simulation FMU. The FMU owns the solver; LabWired owns integer nanosecond boundaries and routed signals.

## Reproduce

Use a native Linux LabWired CLI and an isolated Python environment. Install `fmpy==0.3.26` into that environment. Obtain `Reference-FMUs.zip` from the official [Modelica Association Reference FMUs v0.0.42 release](https://github.com/modelica/Reference-FMUs/releases/tag/v0.0.42). The harness pins its SHA-256 and both individual model hashes. It performs no network access and does not commit or redistribute third-party FMUs.

From the core repository:

```sh
python tools/cosim/check_fmi_reference.py \
  --labwired /path/to/labwired \
  --reference-zip /path/to/Reference-FMUs.zip \
  --chip configs/chips/stm32f103.yaml
```

The check generates temporary manifests with `adapter: external_process` and an executable wrapper invoking the worker in the current Python environment. Variable names are matched to FMI Real input/output causality. It checks startup, state evolution, deterministic repeat output, positive/negative routed inputs, and seven invalid hash/input/variable/time-step refusals. The worker rejects non-contiguous boundaries, nonfinite Real inputs/outputs, mismatched model hashes and unsupported FMI types rather than claiming success.

## Evidence (2026-12-02)

On work-1: FMPy 0.3.26, Reference FMUs v0.0.42, existing native labwired-cli 0.26.0 (binary SHA-256 `689a835e9ae053944af68c08ea1b071c4e89acb8c4981f4cde1b169d68d2eb45`; binary source commit not independently established).

- Dahlquist: initial x=1; ten 100 ms steps yielded x=0.3486784401; repeat runner JSON byte-identical.
- Feedthrough: three 10 ms boundaries at +2.75 and -3.0 each returned the corresponding input.
- Seven negative worker checks passed.
- Test command completed with exit 0. This is native runner evidence, not portable firmware or deployed Flex evidence.

## Boundaries and next gate

**Trusted local native execution only.** An FMU contains executable native code. Hash pinning establishes identity, not safety. The worker is not a security sandbox. Do not expose it to untrusted uploads or hosted jobs until the execution provider enforces isolation (no network/secrets, bounded CPU/memory/storage/wall time and artifact-only access).

Only FMI 2.0 Co-Simulation scalar Real ports, contiguous fixed communication steps and the initialization boundary are exercised. The bridge does not validate physical accuracy, units, algebraic loops, FMI 3 clocks/early return, Model Exchange, SSP, target firmware or browser parity. No new solver or canonical graph. `adapter: fmi` remains unsupported and Flex still rejects external-process models.

Next: use this existing runner contract behind an isolated provider, pin source/provenance in evidence, validate units and explicit sampling policy, implement the production adapter without a second scheduler, and run a real portable-firmware closed-loop fixture with a Modelica-derived FMU. Retire duplicated physics only after reference parity and performance evidence.

Tracking: w1ne/labwired#3246, w1ne/labwired#3483, w1ne/labwired-core#2018.
