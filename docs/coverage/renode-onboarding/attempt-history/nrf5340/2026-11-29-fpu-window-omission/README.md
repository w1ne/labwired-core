# nRF5340 FPU window omission

This is a profile-boundary check for `nrf5340`, outside the imported 245-platform
Renode inventory. The inventory scoreboard remains **245 descriptors; 231
booted; 231 boot-and-smoke passed; 14 `not_run`; 0 failed among attempted
runs**.

## Finding

The vendored Nordic nRF5340 SVD declares `FPU_S` as an `alternatePeripheral` of
`DCNF_S`; both use base `0x50000000`. The profile already maps that shared page
as `dcnf`, but also carried a separate `nrf5340_fpu_stub` at reserved address
`0x50002000`. That extra address has no silicon peripheral and is not needed by
the boot fixture.

Removed the fabricated FPU window and ran the unmodified Zephyr v3.7
`nrf5340dk/nrf5340/cpuapp` survival gate with `LABWIRED_TRACE_VIOLATIONS=1`:

```sh
LABWIRED_TRACE_VIOLATIONS=1 CARGO_BUILD_JOBS=1 CARGO_INCREMENTAL=0 \
  cargo test -p labwired-core --test gates \
  firmware_survival::test_nrf5340_zephyr_survival -- --exact --nocapture
```

Result: **1 passed, 0 failed**. The gate asserts the Zephyr hello-world UART
banner. The committed run log contains no `BUS_VIOLATION` line, so this boot
does not access the removed `0x50002000` window.

Descriptor checks also passed: SVD conformance **2/2**, chip-conformance
generation **8/8** (nRF5340 remains L1; the declared peripheral count changes
from 22 to 21), and known-stub registry checks **7/7**. These checks validate
the narrowed descriptor and generated records; they are not additional platform
boot measurements.

## Boundary

This proves only that the Zephyr cpuapp boot path does not need the fabricated
reserved-address mapping. The shared `0x50000000` page is still a zero-answering
DCNF stub; DCNF behavior and the SVD's overlaid FPU register semantics are not
modeled. This run does not test Cortex-M33 floating-point instruction/context
behavior, FPU events, TrustZone, or silicon parity.

The scoreboard files were not changed because `nrf5340` is not in the imported
245-platform set.
