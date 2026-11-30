# nRF54L15 UICR erased register file (2026-11-29)

## Finding

The nRF54L15 profile mapped UICR at `0x00FFD000` to a zero-answering stub.
The vendored Nordic `nrf54l15.svd` defines `GLOBAL_UICR_S` there. Its 417
expanded 32-bit register words reset to `0xFFFFFFFF`, the erased RRAM value.
Zero can change protection and boot configuration reads, so the stub did not
describe a blank part.

## Change

- Mapped UICR to the existing declarative SVD register file
  `configs/peripherals/nrf54l15/global_uicr_s.yaml`.
- Removed the obsolete `nrf54l_uicr_stub` allowlist entry.
- Added a gate that reads all 417 declared UICR words and checks the erased
  reset value. The SVD conformance gate checks the generated register file
  against the vendored SVD.
- Added the active descriptor to the nRF54L15 validation source watch list and
  embedded it for filesystem-free builds.

## Evidence

Logs in this directory record the commands and results:

- `uicr-test.log`: all 417 register reads passed (1/1 test).
- `nrf54l15-tests.log`: nRF54L15 integration tests passed (22/22), including
  the UICR test, FICR, RRAMC, the smart-ring probe, and the Zephyr flash sample.
- `firmware-survival.log`: bare smoke, unmodified Zephyr v4.4 hello-world, and
  DK LED0 survival passed (3/3).
- `svd-conformance.log`: both SVD conformance tests passed (2/2).
- `embedded-descriptor-registry.log`: the embedded descriptor registry check
  passed (1/1).
- `zero-stub-negative-control-incomplete.log` is an interrupted attempt. Cargo
  started a rebuild but produced no test result before it was stopped. It does
  not support a pass or fail claim.

The firmware exercise matrix and model ratings generators both passed their
`--check` modes. The validation source-watch check completed with 0 matching,
0 changed, and 9 historical captures unverified because those records lack a
model digest. Those nine records predate this change.

## Limits

This is a declarative register file, not an RRAM programmer. Register writes
use generic volatile register-file behavior. The model does not implement
RRAMC gating, RRAM write-once rules, erase, protection actions, or per-device
provisioning. Reserved UICR gaps are also not populated as erased words.

nRF54L15 is outside the imported 245-platform Renode inventory. The committed
scoreboard remains **245 descriptors; 231 booted; 231 booted and smoke-passing;
14 `not_run`; 0 failed attempted runs**. No inventory refresh or aggregation
was performed.
